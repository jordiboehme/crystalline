//! The provisioning bundle a connected machine installs from (0.39.0): what
//! one account's decision admits of one domain, with every file's bytes.
//!
//! The decision is the account's own, kept on its rows here, whatever role
//! the account has: the machine that asks installs on its own side, so an
//! admin's forwarded decision is never this server's `config.yaml`. A
//! MANIFEST default (`provisioning: allow`) stands in for an account that
//! decided nothing; an undecided or denied domain has an empty bundle.

use std::collections::BTreeSet;

use crystalline_core::config::Provision;
use crystalline_core::manifest::ArtifactType;
use crystalline_core::provision::{
    artifact_key, filter_artifacts, mcp_key, resolve_source_roots, scan_domain, skill_engram_files,
};
use crystalline_core::served_skill::{SkillReach, contained_skills_root, skill_reach};

use super::skill_engrams::SkillFileBytes;
use super::*;
use crate::scope::{DecisionHolder, Scope};

/// One file of a bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleFile {
    /// Its kind folder: `skills`, `commands`, `agents` or `mcps`.
    pub kind: &'static str,
    /// Its path inside the kind folder, `/`-separated.
    pub path: String,
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// Whether it is installed executable.
    pub executable: bool,
}

/// What one account's decision admits of one domain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProvisionBundle {
    /// The keys of the admitted artifacts, the optional ones taken among
    /// them, sorted.
    pub keys: Vec<String>,
    /// Every file of those artifacts, skills first.
    pub files: Vec<BundleFile>,
    /// Whether the domain's MANIFEST default (`provisioning: allow`) admits
    /// them, because the account decided nothing: the connected machine
    /// then tells the person once, as it does for a local domain's default.
    pub by_default: bool,
}

impl Engine {
    /// The bundle of `domain` for `account`, read through `scope`: its
    /// skills as this server serves them to the account (a skill engram
    /// wins a name a folder skill shares), and its commands, agents and MCP
    /// servers from folders inside the domain, filtered by the same
    /// decision. An MCP server travels as `mcps/<name>.json` with its
    /// `name` and `server`. A domain `scope` may not see is refused as
    /// unknown; an undecided or denied one has an empty bundle.
    pub async fn provision_bundle(
        &self,
        domain: &str,
        scope: &Scope,
        account: &str,
    ) -> Result<ProvisionBundle> {
        self.require_domain(domain, scope).await?;
        let (hidden, domains) = self.skill_domains(scope).await?;
        let Some((_, entry)) = domains.into_iter().find(|(name, _)| name == domain) else {
            return Err(EngineError::NotFound(format!("domain '{domain}'")));
        };
        // A row that cannot be read is no decision to remove anything by:
        // the machine that asked keeps what it installed and its cache.
        if let Some(access) = self.domain_access.get() {
            let rows = access
                .provision_decisions(account)
                .await
                .map_err(|e| EngineError::Internal(e.to_string()))?;
            if matches!(rows.get(domain), Some(None)) {
                return Err(EngineError::Internal(format!(
                    "the provisioning decision of '{account}' on '{domain}' cannot be read here; nothing changes until it is decided again"
                )));
            }
        }
        let holder = DecisionHolder::Account(account.to_string());
        let effective = self
            .effective_among(&holder, [(&domain.to_string(), &entry)])
            .await?
            .remove(domain);
        let by_default = effective.as_ref().is_some_and(|e| e.is_default());
        let decision: Option<Provision> = effective.and_then(|e| e.decision().cloned());
        let Some(decision) = decision else {
            return Ok(ProvisionBundle::default());
        };
        let mut keys = BTreeSet::new();
        let mut files = Vec::new();
        // Skills: what this server serves the account.
        let only = match skill_reach(Some(&decision)) {
            SkillReach::Nothing => None,
            SkillReach::Names(names) => Some(Some(names)),
            SkillReach::Everything => Some(None),
        };
        if let Some(only) = only {
            let skills = self
                .domain_skills(
                    domain,
                    &entry,
                    scope,
                    &hidden,
                    only,
                    SkillFileBytes::Read,
                    true,
                    |skill| decision.selects(&skill.provision_key(), skill.is_optional()),
                )
                .await
                .map_err(EngineError::Internal)?;
            for skill in &skills {
                keys.insert(skill.provision_key());
                for file in skill_engram_files(skill) {
                    let Some(bytes) = file.generated.as_ref() else {
                        continue;
                    };
                    files.push(BundleFile {
                        kind: "skills",
                        path: file.rel.clone(),
                        bytes: bytes.to_vec(),
                        executable: file.executable,
                    });
                }
            }
        }
        // Commands, agents and MCP servers: from folders inside the domain.
        let owned_domain = domain.to_string();
        let owned_entry = entry.clone();
        let rest = tokio::task::spawn_blocking(move || {
            let roots: Vec<_> = resolve_source_roots(&owned_domain, &owned_entry)
                .into_iter()
                .filter(|(kind, _)| *kind != ArtifactType::Skills)
                .filter_map(|(kind, root)| {
                    contained_skills_root(&owned_domain, &owned_entry, &root)
                        .map(|inside| (kind, inside))
                })
                .collect();
            let (artifacts, _notices) = scan_domain(&owned_domain, &roots);
            let admitted = filter_artifacts(&artifacts, &decision);
            let mut keys = Vec::new();
            let mut files = Vec::new();
            for file in &admitted.files {
                let Ok(bytes) = std::fs::read(&file.source) else {
                    continue;
                };
                keys.push(artifact_key(file));
                files.push(BundleFile {
                    kind: file.kind.id(),
                    path: file.rel.clone(),
                    bytes,
                    executable: file.executable,
                });
            }
            for mcp in &admitted.mcps {
                let server: Value = serde_json::from_str(&mcp.server_json).unwrap_or(Value::Null);
                let body = serde_json::json!({ "name": mcp.name, "server": server });
                keys.push(mcp_key(mcp));
                files.push(BundleFile {
                    kind: "mcps",
                    path: format!("{}.json", mcp.name),
                    bytes: serde_json::to_vec_pretty(&body).unwrap_or_default(),
                    executable: false,
                });
            }
            (keys, files)
        })
        .await
        .map_err(|e| EngineError::Internal(e.to_string()))?;
        keys.extend(rest.0);
        files.extend(rest.1);
        Ok(ProvisionBundle {
            keys: keys.into_iter().collect(),
            files,
            by_default,
        })
    }
}

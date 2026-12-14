//! Owner-private domains and the gate to the connected sources.
//!
//! A domain is owner-private when only the machine owner reads it: it is a
//! local domain (registered here, not a copy a connected server hides, not
//! a mount, not virtual on a shared database), it has no GitHub origin (an
//! origin backs its Reflection up to a repository others read), and no
//! account other than the instance admins has any right on it, while the
//! anonymous tier and the open MCP tier reach nothing on it. On this
//! machine an instance admin stands in for the owner. Only a page of such a
//! domain, written by the owner, may draw on the domains a connected server
//! serves ([`Engine::may_reach_mounts`]).
//!
//! An agent of the loops (`Scope::Agent`) reads every private domain, the
//! owner-private ones included: only an admin creates one, so that is access
//! an admin delegated. [`caller_is_owner`] still refuses an agent.

use super::reflection::EngramFact;
use super::*;
use crate::scope::{PageReaders, Scope};

/// The most facts one `engram_facts` answer carries; past it the answer is
/// cut and says `truncated`.
pub const FACTS_CAP: usize = 5000;

/// Whether `scope` is the machine owner: a stdio session or a command
/// (`Scope::Unrestricted`), or an instance admin, who stands in for the
/// owner on this machine.
pub fn caller_is_owner(scope: &Scope) -> bool {
    matches!(scope, Scope::Unrestricted | Scope::User { admin: true, .. })
}

impl Engine {
    /// Whether `domain` is a local domain only the owner (and the instance admins) may reach.
    pub async fn owner_private(&self, domain: &str) -> Result<bool> {
        // An entry that cannot be read is no owner's: fail closed.
        let Ok(entry) = self.domain_entry(domain) else {
            return Ok(false);
        };
        if entry.origin.is_some()
            || !self.knows_domain(domain)
            || self.shadowed_domains().contains(domain)
            || self
                .sources()
                .is_some_and(|sources| sources.holder_of(domain).is_some())
        {
            return Ok(false);
        }
        if entry.is_virtual() && self.store_is_shared().await {
            return Ok(false);
        }
        let Some(access) = self.domain_access.get() else {
            // No accounts store: the machine owner is the only reader. One
            // that could not be opened, or appeared later, fails closed.
            return Ok(self.readers_unknown().is_none());
        };
        let internal = |e: anyhow::Error| EngineError::Internal(e.to_string());
        if !access.has_private_record(domain).await.map_err(internal)? {
            return Ok(false);
        }
        let Some(mut accounts) = access.readers_of(domain).await.map_err(internal)? else {
            return Ok(false);
        };
        match access.page_readers(domain).await.map_err(internal)? {
            PageReaders::Everyone => return Ok(false),
            PageReaders::Accounts(readers) => accounts.extend(readers),
        }
        for account in &accounts {
            if !access.account_is_admin(account).await.map_err(internal)? {
                return Ok(false);
            }
        }
        // The anonymous tier, and the open MCP tier, which is anonymous
        // outside the domains GitHub governs.
        let anonymous = access
            .visibility(&Scope::Anonymous)
            .await
            .map_err(internal)?;
        if anonymous.screen().admits(domain) {
            return Ok(false);
        }
        let agent = self
            .config
            .read()
            .unwrap()
            .github_agent_identity()
            .map(str::to_string);
        if let Some(agent) = agent {
            let open_tier = access
                .open_tier_visibility(&agent)
                .await
                .map_err(internal)?;
            if open_tier.screen().admits(domain) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a write by `scope` into `page_domain` may reach the domains a connected server serves.
    pub async fn may_reach_mounts(&self, page_domain: &str, scope: &Scope) -> Result<bool> {
        if self.sources().is_none() || !caller_is_owner(scope) {
            return Ok(false);
        }
        // Any read limit closes them for now, `lifted` included. Task 8
        // adds `read_limit::Limit::mounts`, the mounted domains a limited
        // request may still reach; this line then reads that field.
        if crate::read_limit::current().is_some() {
            return Ok(false);
        }
        self.owner_private(page_domain).await
    }

    /// The facts of the engrams of `domain` a connected machine asks for: those
    /// `permalinks` name and those a `folders` glob matches (`*` and `?` stay
    /// inside one folder, `**` crosses folders). Answered as
    /// `{ domain, facts: [{ permalink, title, status, checksum, mtime }], truncated }`,
    /// sorted by permalink and cut at [`FACTS_CAP`]. A domain `scope` may not
    /// read is the unknown-domain error; the MANIFEST and the reflections
    /// are never listed.
    pub async fn engram_facts_for(
        &self,
        domain: &str,
        permalinks: &[String],
        folders: &[String],
        scope: &Scope,
    ) -> Result<Value> {
        self.engram_facts_inner(domain, permalinks, folders, scope, FACTS_CAP)
            .await
    }

    /// [`Engine::engram_facts_for`] with the cap spelled out, so a test need
    /// not write [`FACTS_CAP`] engrams.
    #[doc(hidden)]
    #[cfg(any(test, feature = "testing"))]
    pub async fn engram_facts_capped(
        &self,
        domain: &str,
        permalinks: &[String],
        folders: &[String],
        scope: &Scope,
        cap: usize,
    ) -> Result<Value> {
        self.engram_facts_inner(domain, permalinks, folders, scope, cap)
            .await
    }

    async fn engram_facts_inner(
        &self,
        domain: &str,
        permalinks: &[String],
        folders: &[String],
        scope: &Scope,
        cap: usize,
    ) -> Result<Value> {
        self.require_domain(domain, scope).await?;
        let mut globs = globset::GlobSetBuilder::new();
        for folder in folders {
            let glob = globset::GlobBuilder::new(folder)
                .literal_separator(true)
                .build()
                .map_err(|e| EngineError::Invalid(format!("'{folder}' is not a glob: {e}")))?;
            globs.add(glob);
        }
        let globs = globs
            .build()
            .map_err(|e| EngineError::Invalid(format!("the folder globs do not compile: {e}")))?;
        let mut facts: BTreeMap<String, EngramFact> = BTreeMap::new();
        if let Some(id) = self.reader().domain_id(domain).await? {
            if !permalinks.is_empty() {
                facts.extend(self.cited_facts(id, permalinks.to_vec()).await?);
            }
            if !folders.is_empty() {
                let listed = self.engram_facts(id, domain).await?;
                facts.extend(listed.into_iter().filter(|(p, _)| globs.is_match(p)));
            }
        }
        // The MANIFEST is no engram row, so only the reflections folder needs
        // leaving out. It is the file's path that says so: with Reflection off
        // a file there is indexed as an engram under any `permalink:` it sets.
        // Both backends fold case in the prefix filter, as `is_under_reflections`
        // does, so `Reflections/` is found too.
        if !facts.is_empty() {
            let hidden: HashSet<String> = self
                .reader()
                .list_engrams(domain, Some("reflections/"), None)
                .await?
                .into_iter()
                .filter(|d| crystalline_core::reflection::is_under_reflections(&d.path))
                .map(|d| d.permalink)
                .collect();
            facts.retain(|p, _| !hidden.contains(p));
        }
        let truncated = facts.len() > cap;
        let facts: Vec<Value> = facts
            .into_values()
            .take(cap)
            .map(|f| {
                json!({
                    "permalink": f.permalink,
                    "title": f.title,
                    "status": f.status,
                    "checksum": f.checksum,
                    "mtime": f.mtime,
                })
            })
            .collect();
        Ok(json!({ "domain": domain, "facts": facts, "truncated": truncated }))
    }
}

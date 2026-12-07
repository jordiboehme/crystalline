//! The skills a caller may be served: the built-ins, then the skills of every
//! domain the caller may read, in registration order.
//!
//! Two seams are left open on purpose. `domain_skills` is where Part 2 puts a
//! domain's skill engrams ahead of its folder skills; Part 1 has none. And
//! `selected_by` is the decision filter: Part 1 reads the domain's own
//! config.yaml decision (`DomainEntry::provision`), Part 3 replaces what it
//! reads with a decision store chosen per caller inside
//! [`Engine::served_skills`]. The filter is here already, before Part 3, so
//! that a shared instance never serves the skills of a domain nobody decided
//! on, even if Part 3 slips to a later release: undecided serves none, for
//! every caller, the machine owner included.
//!
//! Folder skills are read from disk, which is the main version of a domain,
//! so review mode does not apply to them. The design's rule that the caller's
//! own domain view decides which version is served (5.2) applies to skill
//! engrams and lands with them in Part 2.
//!
//! Read access goes through [`Engine::hidden_for`], which covers the caller's
//! screens, shadowed connected-server domains, unregistered rows and the read
//! limit of the current task, so an unattended caller is served no skill of a
//! domain its limit hides.

use crystalline_core::config::{DomainEntry, Provision};
use crystalline_core::served_skill::{
    BUILT_IN_SKILL_PREFIX, ServedSkill, built_in_skills, folder_skills, skill_prefix_for_domain,
};

use super::*;
use crate::scope::Scope;

impl Engine {
    /// Built-ins, then the skills of every domain `scope` may read, in
    /// registration order, each kept only when the domain's config.yaml
    /// decision selects it (undecided: none). Part 3 picks the decision store
    /// per caller inside this function.
    pub async fn served_skills(&self, scope: &Scope) -> Result<Vec<ServedSkill>> {
        let mut served = built_in_skills();
        for (domain, entry) in self.skill_domains(scope).await? {
            let decision = entry.provision.as_ref();
            served.extend(
                self.domain_skills(&domain, &entry, scope)
                    .await
                    .into_iter()
                    .filter(|skill| selected_by(decision, skill)),
            );
        }
        Ok(served)
    }

    /// One skill by URI prefix and name, under the same rules as
    /// [`Engine::served_skills`]; `None` for an unknown, unreadable or
    /// unselected one. A built-in is answered without touching a domain, and
    /// a domain skill reads only its own domain, after the same visibility
    /// check, so a single read never scans every domain.
    pub async fn served_skill(
        &self,
        scope: &Scope,
        prefix: &str,
        name: &str,
    ) -> Result<Option<ServedSkill>> {
        if prefix == BUILT_IN_SKILL_PREFIX {
            return Ok(built_in_skills().into_iter().find(|s| s.name == name));
        }
        let Some(domain) = prefix.strip_prefix(&skill_prefix_for_domain("")) else {
            return Ok(None);
        };
        if self.hidden_for(scope).await?.contains(domain) {
            return Ok(None);
        }
        let Some(entry) = self.registered_domain_entries().shift_remove(domain) else {
            return Ok(None);
        };
        if entry.is_virtual() {
            return Ok(None);
        }
        Ok(self
            .domain_skills(domain, &entry, scope)
            .await
            .into_iter()
            .find(|s| s.name == name && selected_by(entry.provision.as_ref(), s)))
    }

    /// The skills of every domain `scope` may read, in registration order,
    /// with no decision filter. [`Engine::served_skills`] is the built-ins
    /// plus these, filtered by the decision. Part 3 uses it to check a take
    /// or skip and for the new-skill notice.
    pub async fn all_domain_skills(&self, scope: &Scope) -> Result<Vec<ServedSkill>> {
        let mut skills = Vec::new();
        for (domain, entry) in self.skill_domains(scope).await? {
            skills.extend(self.domain_skills(&domain, &entry, scope).await);
        }
        Ok(skills)
    }

    /// The skills one domain ships, unfiltered: its skill engrams first (Part
    /// 2; none yet), then its folder skills. The folder read runs on the
    /// blocking pool, since it reads every file; a skill left out is logged
    /// with its domain, not returned.
    async fn domain_skills(
        &self,
        domain: &str,
        entry: &DomainEntry,
        _scope: &Scope,
    ) -> Vec<ServedSkill> {
        let (owned_domain, owned_entry) = (domain.to_string(), entry.clone());
        match tokio::task::spawn_blocking(move || folder_skills(&owned_domain, &owned_entry)).await
        {
            Ok((skills, notices)) => {
                for notice in notices {
                    tracing::warn!(domain, "{notice}");
                }
                skills
            }
            Err(e) => {
                tracing::warn!(domain, "reading the domain's skills folder failed: {e}");
                Vec::new()
            }
        }
    }

    /// The domains `scope` may read that can ship skills (every one but a
    /// virtual domain), in registration order.
    async fn skill_domains(&self, scope: &Scope) -> Result<Vec<(String, DomainEntry)>> {
        let hidden = self.hidden_for(scope).await?;
        Ok(self
            .registered_domain_entries()
            .into_iter()
            .filter(|(name, entry)| !hidden.contains(name) && !entry.is_virtual())
            .collect())
    }
}

/// The Part 1 decision filter: an undecided domain serves none of its skills,
/// a decided one the skills its decision selects. Kept apart so Part 3 can
/// swap the decision it reads.
fn selected_by(decision: Option<&Provision>, skill: &ServedSkill) -> bool {
    decision.is_some_and(|p| p.selects(&skill.provision_key(), skill.is_optional()))
}

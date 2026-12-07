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
//!
//! A subscriber is told when its own skill list moves
//! ([`Engine::announce_skills_changed`]), with these known limits:
//!
//! - The daemon's watcher sees only domain roots, so a skills folder outside
//!   the domain folder (`../tools/skills`, or an origin's artifact mirror) is
//!   announced at that domain's next sync, not when its files change.
//! - The fingerprint is of [`Engine::served_skills`], not of what an agent
//!   outside a run is given (built-ins only), so an agent may be told about a
//!   list it does not see yet. Harmless.
//! - A hand edit of a domain's `provision` in config.yaml takes effect at the
//!   next daemon start, and nothing announces it: the running engine keeps
//!   its startup snapshot ahead of the file (`registered_domain_entries`,
//!   `union_registrations`). Decisions made through `provision` (tool, CLI,
//!   control socket) are announced.
//! - Whether a host re-lists skills on `notifications/resources/list_changed`
//!   is not verified (SEP-2640 has no skills-specific notification). It is
//!   sent because it is the closest signal; nothing in Crystalline depends on
//!   a host acting on it.

use crystalline_core::config::{DomainEntry, Provision};
use crystalline_core::served_skill::{
    BUILT_IN_SKILL_PREFIX, ServedSkill, built_in_skills, folder_skills, skill_prefix_for_domain,
    skills_fingerprint,
};

use super::*;
use crate::scope::Scope;
use crate::subscribers::{ListSubscribers, Subscriber, ToolListSink};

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

    /// Register a subscription sink with the caller's scope, seeding the
    /// fingerprint of the caller's skill list, so the first change after it
    /// is detected exactly. `listen` calls this instead of
    /// [`ListSubscribers::register`].
    ///
    /// The seed is computed exactly as [`Engine::announce_skills_changed`]
    /// recomputes it (inside [`crate::read_limit::lifted`]), so a limit the
    /// subscribing request ran under cannot make the first unrelated sync
    /// look like a change.
    pub async fn register_list_sink(
        &self,
        sink: Arc<dyn ToolListSink>,
        scope: Scope,
    ) -> Subscriber {
        let seed = crate::read_limit::lifted(self.skills_fingerprint_of(&scope))
            .await
            .unwrap_or_default();
        ListSubscribers::register_scoped(self.list_subscribers(), sink, scope, seed)
    }

    /// For every scoped subscriber, recompute the fingerprint of the skills
    /// its scope is served (once per distinct scope) and send
    /// `notifications/resources/list_changed` to the subscribers whose
    /// fingerprint moved. Does nothing while nobody listens.
    ///
    /// Runs inside [`crate::read_limit::lifted`], so the limit of whoever
    /// triggered the announce (an unattended write through `sync_paths_as`)
    /// never narrows another subscriber's list. A scope whose list cannot be
    /// read is logged and left as it was, so it is compared again next time.
    ///
    /// Called at the end of a sync, of a domain removal and of a provisioning
    /// decision. Part 2 calls it after a skill engram write, Part 3 after a
    /// decision change in the auth store. See the module doc for what it
    /// does not see.
    pub async fn announce_skills_changed(&self) {
        let subscribers = self.list_subscribers();
        let scoped = subscribers.scoped();
        if scoped.is_empty() {
            return;
        }
        let moved = crate::read_limit::lifted(async {
            // `Scope` has no `Hash`, so the distinct scopes are kept in a list.
            let mut computed: Vec<(Scope, Option<String>)> = Vec::new();
            let mut moved = Vec::new();
            for (id, scope) in scoped {
                let fingerprint = match computed.iter().find(|(s, _)| *s == scope) {
                    Some((_, fingerprint)) => fingerprint.clone(),
                    None => {
                        let fingerprint = self.skills_fingerprint_of(&scope).await;
                        computed.push((scope, fingerprint.clone()));
                        fingerprint
                    }
                };
                if let Some(fingerprint) = fingerprint
                    && subscribers.skills_moved(id, fingerprint)
                {
                    moved.push(id);
                }
            }
            moved
        })
        .await;
        if !moved.is_empty() {
            subscribers.notify_resource_list_changed(&moved).await;
        }
    }

    /// The fingerprint of the skills `scope` is served, or `None` (logged)
    /// when they cannot be read.
    async fn skills_fingerprint_of(&self, scope: &Scope) -> Option<String> {
        match self.served_skills(scope).await {
            Ok(skills) => Some(skills_fingerprint(&skills)),
            Err(e) => {
                tracing::warn!("reading the skills a subscriber is served failed: {e}");
                None
            }
        }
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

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
//! A skills root must lie inside the domain that declares it. The MANIFEST
//! may point `- skills:` anywhere (`../tools/skills` is a valid way for a
//! local domain to ship tools that live beside it), but its readers were
//! given that domain and nothing else. So for every caller but the machine
//! owner (`Scope::Unrestricted` with no read limit that hides a domain), a
//! root that does not canonicalize to a path inside the domain's own folder,
//! or inside its origin's artifact mirror, is not served at all: no skill
//! from it on any path (`skills/list`,
//! `skills/get`, `resources/read`, `resources/directory/read`, the `skills`
//! tool, the fingerprint). Otherwise an editor of one domain could serve
//! another domain's skills, or any folder near the server with a skill
//! shape, to everybody who reads the first one. The owner can read those
//! folders on disk anyway, so the owner keeps them. A refused root is logged
//! once ([`crate::warn_once`]).
//!
//! The decision is applied before anything is read: an undecided or denied
//! domain's folder is never opened, a pick reads only the folders it names,
//! and a single skill read looks only at the folder of that name.
//!
//! Folder skills are read from disk, which is the main version of a domain,
//! so review mode does not apply to them. The design's rule that the caller's
//! own domain view decides which version is served (5.2) applies to skill
//! engrams and lands with them in Part 2.
//!
//! Read access goes through [`Engine::hidden_for`], which covers the caller's
//! screens, shadowed connected-server domains, unregistered rows and the read
//! limit of the current task, so an unattended caller is served no skill
//! under the prefix of a domain its limit hides. The limit also takes away
//! the owner's exemption from the root rule above: a local unattended run is
//! `Scope::Unrestricted` under a limit, and while that limit hides any
//! domain it is served no root outside its domain, so no other domain's
//! folder (hidden or not) reaches it through a declaring domain it may read.
//!
//! A subscriber is told when its own skill list moves
//! ([`Engine::announce_skills_changed`]), with these known limits:
//!
//! - The daemon's watcher sees only domain roots, so a skills folder outside
//!   the domain folder (an origin's artifact mirror, or `../tools/skills`,
//!   which only the machine owner is served) is announced at that domain's
//!   next sync, not when its files change.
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
use crystalline_core::manifest::ArtifactType;
use crystalline_core::served_skill::{
    BUILT_IN_SKILL_PREFIX, ServedSkill, built_in_skills, contained_skills_root, folder_skills_in,
    is_valid_skill_name, skill_prefix_for_domain, skills_fingerprint, skills_roots,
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
            // The decision first: a domain it serves nothing from is never
            // read, and a pick reads only the folders it names.
            let only = match decision_reach(decision) {
                Reach::Nothing => continue,
                Reach::Names(names) => Some(names),
                Reach::Everything => None,
            };
            served.extend(
                self.domain_skills(&domain, &entry, scope, only)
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
    /// a domain skill reads only the folder of that name in its own domain,
    /// after the same visibility check and the decision, so a single read
    /// never scans a whole skills folder, let alone every domain.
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
        if !is_valid_skill_name(name) {
            return Ok(None);
        }
        if self.hidden_for(scope).await?.contains(domain) {
            return Ok(None);
        }
        let Some(entry) = self.registered_domain_entries().shift_remove(domain) else {
            return Ok(None);
        };
        if entry.is_virtual() {
            return Ok(None);
        }
        match decision_reach(entry.provision.as_ref()) {
            Reach::Nothing => return Ok(None),
            Reach::Names(names) if !names.iter().any(|n| n == name) => return Ok(None),
            Reach::Names(_) | Reach::Everything => {}
        }
        Ok(self
            .domain_skills(domain, &entry, scope, Some(vec![name.to_string()]))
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
            skills.extend(self.domain_skills(&domain, &entry, scope, None).await);
        }
        Ok(skills)
    }

    /// Register a subscription sink with the caller's scope, seeding the
    /// fingerprint of the caller's skill list, so a later change is compared
    /// against the list the caller had when it subscribed. `listen` calls
    /// this instead of [`ListSubscribers::register`].
    ///
    /// The seed is computed before the sink is registered. A change that
    /// lands between the two is announced before the sink is there to hear
    /// it, so it is announced late, at the next announcement (the seed still
    /// holds the older list), not lost.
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
    /// decision. Part 2 calls it after a skill engram write and after a skill
    /// file upload or delete under `assets/skills/`, Part 3 after a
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

    /// The skills one domain ships, unfiltered by the decision: its skill
    /// engrams first (Part 2; none yet), then its folder skills, only the
    /// folders `only` names when it is given. A skills root outside the
    /// domain is left out unless the caller is the machine owner
    /// ([`owner_reads_everywhere`]; see the module doc), and a root that does
    /// not exist (yet) is skipped quietly. The folder read runs on the
    /// blocking pool, since it reads every file; a skill left out is logged
    /// once with its domain, not returned.
    async fn domain_skills(
        &self,
        domain: &str,
        entry: &DomainEntry,
        scope: &Scope,
        only: Option<Vec<String>>,
    ) -> Vec<ServedSkill> {
        let (owned_domain, owned_entry) = (domain.to_string(), entry.clone());
        // Read here: the task-local limit does not reach the blocking pool.
        let owner = owner_reads_everywhere(scope, crate::read_limit::current().as_deref());
        let read = tokio::task::spawn_blocking(move || {
            let mut inside = Vec::new();
            let mut outside = Vec::new();
            for root in skills_roots(&owned_domain, &owned_entry) {
                // Nothing to serve from a folder that is not there (a root
                // not made yet, an origin mirror before its first pull).
                if !root.exists() {
                    continue;
                }
                if owner {
                    inside.push(root);
                } else {
                    match contained_skills_root(&owned_domain, &owned_entry, &root) {
                        Some(canonical) => inside.push(canonical),
                        None => outside.push(root),
                    }
                }
            }
            let (skills, notices) = folder_skills_in(&owned_domain, &inside, only.as_deref());
            (skills, notices, outside)
        })
        .await;
        match read {
            Ok((skills, notices, outside)) => {
                for root in outside {
                    crate::warn_once::warn_once(&format!(
                        "domain `{domain}`: the skills folder {} lies outside the domain, so its skills are served to the machine owner only",
                        root.display()
                    ));
                }
                for notice in notices {
                    // The reader's own notices name the domain already; the
                    // scan's do not.
                    if notice.starts_with("domain `") {
                        crate::warn_once::warn_once(&notice);
                    } else {
                        crate::warn_once::warn_once(&format!("domain `{domain}`: {notice}"));
                    }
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

/// Whether `scope`, under the read limit of the current task, reads a skills
/// root wherever it lies: only the machine owner ([`Scope::Unrestricted`])
/// with no limit, or a limit that hides nothing (the empty limit
/// [`crate::read_limit::lifted`] sets for an announcement). A local
/// unattended run whose limit hides a domain is served like any other
/// reader, or a root outside one domain could carry the hidden domain's
/// skills into the run, and from there into its pull request.
pub(super) fn owner_reads_everywhere(
    scope: &Scope,
    limit: Option<&crate::read_limit::Limit>,
) -> bool {
    matches!(scope, Scope::Unrestricted) && limit.is_none_or(|limit| limit.hidden.is_empty())
}

/// How far a domain's decision reaches before anything is read.
#[derive(Debug, PartialEq, Eq)]
enum Reach {
    /// Undecided or denied: no skill, so the folder is not read.
    Nothing,
    /// A pick (`only`): at most the skills it names, so only those folders
    /// are read. Sorted, each name once.
    Names(Vec<String>),
    /// Everything but the exceptions: the whole folder is read, and
    /// [`selected_by`] decides per skill.
    Everything,
}

/// What `decision` can serve, decided from the decision alone, so
/// [`Engine::served_skills`] and [`Engine::served_skill`] read no folder the
/// decision could not serve from.
fn decision_reach(decision: Option<&Provision>) -> Reach {
    match decision {
        None | Some(Provision::Deny) => Reach::Nothing,
        Some(Provision::All { .. }) => Reach::Everything,
        Some(Provision::Only(keys)) => {
            let mut names: Vec<String> = keys
                .iter()
                .filter_map(|key| {
                    key.strip_prefix(ArtifactType::Skills.id())?
                        .strip_prefix('/')
                })
                .filter(|name| is_valid_skill_name(name))
                .map(str::to_string)
                .collect();
            names.sort();
            names.dedup();
            if names.is_empty() {
                Reach::Nothing
            } else {
                Reach::Names(names)
            }
        }
    }
}

/// The Part 1 decision filter: an undecided domain serves none of its skills,
/// a decided one the skills its decision selects. Kept apart so Part 3 can
/// swap the decision it reads.
fn selected_by(decision: Option<&Provision>, skill: &ServedSkill) -> bool {
    decision.is_some_and(|p| p.selects(&skill.provision_key(), skill.is_optional()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_unlimited_owner_reads_a_root_outside_its_domain() {
        use crate::read_limit::Limit;
        let hides = Limit {
            hidden: ["lab".to_string()].into(),
            ..Limit::default()
        };
        let empty = Limit::default();
        assert!(owner_reads_everywhere(&Scope::Unrestricted, None));
        assert!(owner_reads_everywhere(&Scope::Unrestricted, Some(&empty)));
        assert!(!owner_reads_everywhere(&Scope::Unrestricted, Some(&hides)));
        assert!(!owner_reads_everywhere(&Scope::Anonymous, None));
    }

    #[test]
    fn the_decision_decides_what_is_read_before_any_folder_is_opened() {
        assert_eq!(decision_reach(None), Reach::Nothing);
        assert_eq!(decision_reach(Some(&Provision::Deny)), Reach::Nothing);
        assert_eq!(decision_reach(Some(&Provision::all())), Reach::Everything);
        let except = Provision::All {
            except: vec!["skills/a".into()],
            also: vec![],
        };
        assert_eq!(decision_reach(Some(&except)), Reach::Everything);
        let pick = Provision::Only(vec![
            "skills/zeta".into(),
            "commands/deploy".into(),
            "skills/alpha".into(),
            "skills/zeta".into(),
            "skills/../x".into(),
        ]);
        assert_eq!(
            decision_reach(Some(&pick)),
            Reach::Names(vec!["alpha".into(), "zeta".into()])
        );
        let no_skills = Provision::Only(vec!["commands/deploy".into()]);
        assert_eq!(decision_reach(Some(&no_skills)), Reach::Nothing);
    }
}

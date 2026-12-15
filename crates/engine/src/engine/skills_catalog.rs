//! The skills a caller may be served: the built-ins, then the skills of every
//! domain the caller may read, in registration order.
//!
//! A domain serves its skill engrams ([`Engine::engram_skills`]) ahead of
//! its folder skills, in `domain_skills`; a skill engram wins a name it
//! shares with a folder skill. A virtual domain has no skills folder, so it
//! serves its skill engrams alone. `selected_by` is the decision filter, and
//! the decision it reads follows the caller ([`crate::scope::DecisionHolder`],
//! [`Engine::decision_holder`]): this machine's config.yaml
//! (`DomainEntry::provision`) for the machine's own callers, an admin and the
//! agents an admin made, the account's own rows for a member and the agents a
//! member made, and nothing for a caller no decision applies to. Undecided
//! serves none, for every caller, the machine owner included, so a member
//! never inherits the operator's allow.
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
//! once ([`crate::warn_once`]). A root that is not there serves nothing and
//! logs nothing.
//!
//! A domain registered inside another domain's folder is content of the
//! outer domain too: the outer index holds its engrams. So a root the outer
//! domain declares inside the nested one lies inside the outer domain, and
//! a reader of the outer domain is served its skills under the outer
//! domain's prefix even when the nested domain is hidden from that reader.
//! That reaches no further than the outer index already does.
//!
//! The decision is applied before anything is read: an undecided or denied
//! domain's folder is never opened, a pick reads only the folders it names,
//! and a single skill read looks only at the folder of that name.
//!
//! Folder skills are read from disk, which is the main version of a domain,
//! so review mode does not apply to them. Skill engrams are read through the
//! caller's own view of the domain (design 5.2): in review mode an author is
//! served her drafts, text and files, and everybody else the team's version.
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
//! - A subscriber's list is computed by the rule its answers follow
//!   ([`Engine::skills_for`]). A `listen` session's audience is derived
//!   again from the session at every compute (`SkillAudience::Live`): the
//!   built-ins only for an agent outside its run, else its scope under the
//!   read limit its leases give it now. So a run that ends or a lease that
//!   is given back or revoked takes effect at the next announce (the
//!   subscriber is told once, as its list moved), never at the moment it
//!   happens. A fixed reader registered with a read limit is pinned to the
//!   domains it could read when it subscribed: a domain registered or
//!   renamed later stays hidden from it.
//! - A `listen` keeps the identity its scope had at subscribe time: the
//!   account, its admin flag and an agent's loop binding come from the
//!   request that subscribed and are not read again. An account made admin
//!   or demoted while it listens keeps its old list until it subscribes
//!   again.
//! - A grant or revoke of domain access (membership, visibility) is not
//!   announced: the auth store has no hook into the engine. A subscriber
//!   whose access changed is told at the next announce for another reason,
//!   or when it subscribes again.
//! - A change of whose decision a reader goes by
//!   ([`crate::scope::DecisionHolder`]) without a decision written is not
//!   announced either: an agent's creator disabled, enabled again, made
//!   admin, demoted or removed, or the agent's own row deleted, while the
//!   agent listens. The holder is read again at every compute, so the
//!   listener is told at the next announce for another reason, or when it
//!   subscribes again.
//! - The skill watch treats an engram written in a domain that has skill
//!   engrams as a possible change (a new engram, or a new title, can
//!   resolve a link a skill shows as written), so every such write costs
//!   one fingerprint pass per quiet period while somebody listens. The pass
//!   reads the skill engrams' texts and the attachment rows, never the bytes
//!   of a skill engram's files: their digests come from the rows, and each
//!   file is only opened and its size taken, so a file serving cannot read
//!   leaves its skill out of the fingerprint as it leaves it out of the
//!   list. An engram written in a domain with no skill engram is not read
//!   again.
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
    BUILT_IN_SKILL_PREFIX, ServedSkill, SkillOrigin, SkillReach, built_in_skills,
    contained_skills_root, folder_skills_in, is_valid_skill_name, skill_prefix_for_domain,
    skill_reach, skills_fingerprint, skills_roots,
};

use super::skill_engrams::SkillFileBytes;
use super::*;
use crate::scope::Scope;
use crate::subscribers::{
    ListSubscribers, SkillAudience, SkillReader, SkillSubject, Subscriber, ToolListSink,
};

impl Engine {
    /// Built-ins, then the skills of every domain `scope` may read, in
    /// registration order, each kept only when the caller's own decision for
    /// the domain selects it (undecided: none). The decisions are read once
    /// per call, from the store of the caller's [`Engine::decision_holder`]
    /// (`Engine::decisions_among`).
    pub async fn served_skills(&self, scope: &Scope) -> Result<Vec<ServedSkill>> {
        self.served_skills_as(scope, SkillFileBytes::Read, Reading::Lenient)
            .await
    }

    /// The machine's skill engrams, to be copied as files for a harness that
    /// reads skills from disk: [`Engine::served_skills`] for
    /// [`Scope::Unrestricted`] (this machine's own decisions in config.yaml)
    /// outside any read limit, kept to [`SkillOrigin::Engram`], so a file
    /// domain's and a virtual domain's skill engrams alike, and no folder
    /// skill (those are copied from their folders). Every file carries its
    /// digest (`sha256:<hex>`). Its bytes are filled only for the skills
    /// `with_bytes` names as `(domain, name)` and are empty otherwise, so a
    /// session start with nothing changed moves only digests. A named skill
    /// is read again on its own, and its digests are those of the bytes
    /// read; one that cannot be read by then keeps its digests without
    /// bytes, so its copies are kept, not retired.
    ///
    /// Outside the read limit on purpose: the caller reconciles the whole
    /// machine, and a narrower list would retire other domains' copies. For
    /// the same reason a domain whose skill engrams cannot be listed fails
    /// the whole call (a strict reading) instead of reading as a domain
    /// with none: the caller then keeps every copy. A single skill left out
    /// (over the limits, a file that cannot be opened) is left out here as
    /// serving leaves it out. No folder skill is read.
    pub async fn served_skill_files(
        &self,
        with_bytes: &[(String, String)],
    ) -> Result<Vec<ServedSkill>> {
        crate::read_limit::lifted(async {
            let scope = Scope::Unrestricted;
            let listed = self
                .served_skills_as(&scope, SkillFileBytes::DigestsOnly, Reading::Strict)
                .await?;
            let mut out = Vec::new();
            for skill in listed {
                let SkillOrigin::Engram { domain, .. } = &skill.origin else {
                    continue;
                };
                let wanted = with_bytes
                    .iter()
                    .any(|(d, n)| d == domain && *n == skill.name);
                if !wanted {
                    out.push(with_digests(skill, false));
                    continue;
                }
                match self
                    .served_skill(&scope, &skill.prefix, &skill.name)
                    .await?
                {
                    Some(read) if matches!(read.origin, SkillOrigin::Engram { .. }) => {
                        out.push(with_digests(read, true));
                    }
                    // Listed a moment ago but not read now: kept by its
                    // digests, so its copies stay as they are.
                    _ => out.push(with_digests(skill, false)),
                }
            }
            Ok(out)
        })
        .await
    }

    /// [`Engine::served_skills`], with the skill engrams' files read or only
    /// their digests taken ([`SkillFileBytes`]), and a domain whose skill
    /// engrams cannot be listed skipped or failing the call ([`Reading`]).
    async fn served_skills_as(
        &self,
        scope: &Scope,
        bytes: SkillFileBytes,
        reading: Reading,
    ) -> Result<Vec<ServedSkill>> {
        let mut served = built_in_skills();
        let holder = self.decision_holder(scope).await?;
        let (hidden, domains) = self.skill_domains(scope).await?;
        let decisions = self
            .decisions_among(&holder, domains.iter().map(|(d, e)| (d, e)))
            .await?;
        for (domain, entry) in domains {
            let decision = decisions.get(&domain);
            // The decision first: a domain it serves nothing from is never
            // read, and a pick reads only the folders it names.
            let only = match skill_reach(decision) {
                SkillReach::Nothing => continue,
                SkillReach::Names(names) => Some(names),
                SkillReach::Everything => None,
            };
            let skills = self
                .domain_skills(
                    &domain,
                    &entry,
                    scope,
                    &hidden,
                    only,
                    bytes,
                    reading.reads_folders(),
                    |skill| selected_by(decision, skill),
                )
                .await;
            served.extend(reading.take(&domain, skills)?);
        }
        served.extend(self.connected_skills(scope, None).await);
        Ok(served)
    }

    /// The skills this machine installed from connected domains (0.39.0),
    /// read from their cached bundles under this machine's names: served to
    /// this machine's owner only, outside any read limit, as the harnesses
    /// they were installed into hold them. Only the skill named `only` when
    /// it is given. No server is asked.
    async fn connected_skills(
        &self,
        scope: &Scope,
        only: Option<(&str, &str)>,
    ) -> Vec<ServedSkill> {
        // A run reads no connected skill, whatever its limit hides: a skill
        // is no read of the mounted domains the run may reach.
        let limit = crate::read_limit::current();
        if !owner_reads_everywhere(scope, limit.as_deref())
            || limit.is_some_and(|limit| limit.is_run())
        {
            return Vec::new();
        }
        let Some(set) = self.sources() else {
            return Vec::new();
        };
        let only = only.map(|(domain, name)| (domain.to_string(), name.to_string()));
        tokio::task::spawn_blocking(move || {
            let connected = crystalline_remote::connected_provision(&set);
            let mut skills = Vec::new();
            for (local, entry) in connected.entries {
                let names = match &only {
                    Some((domain, _)) if *domain != local => continue,
                    Some((_, name)) => Some(vec![name.clone()]),
                    None => None,
                };
                let Some(root) = entry.file_path() else {
                    continue;
                };
                let (found, _notices) = crystalline_core::served_skill::folder_skills_in(
                    &local,
                    &[root.join("skills")],
                    names.as_deref(),
                );
                skills.extend(found);
            }
            skills
        })
        .await
        .unwrap_or_default()
    }

    /// The connected domain (this machine's name for it) and its server
    /// that ship the skill `name` (bare, or `<domain>/<name>`), read from
    /// the cached bundles as this machine's owner sees them, whatever the
    /// current read limit. `None` when no connected domain ships it.
    pub async fn connected_skill_home(&self, name: &str) -> Option<(String, String)> {
        let (domain, bare) = match name.split_once('/') {
            Some((domain, bare)) => (Some(domain), bare),
            None => (None, name),
        };
        let skills =
            crate::read_limit::lifted(self.connected_skills(&Scope::Unrestricted, None)).await;
        let hit = skills.into_iter().find(|skill| {
            skill.name == bare && domain.is_none_or(|d| skill.prefix == skill_prefix_for_domain(d))
        })?;
        let local = hit
            .prefix
            .strip_prefix(&skill_prefix_for_domain(""))?
            .to_string();
        let source = self.sources()?.holder_of(&local)?;
        Some((local, source))
    }

    /// One skill by URI prefix and name, under the same rules as
    /// [`Engine::served_skills`] (the caller's own decision); `None` for an
    /// unknown, unreadable or unselected one. A built-in is answered without
    /// touching a domain, and a domain skill reads only its own domain,
    /// after the same visibility check and the decision: the skill engram
    /// texts (the name is in the text) but only the files of the one of that
    /// name, and only the folder of that name, so a single read never scans
    /// a whole skills folder, let alone every domain.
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
        let hidden = self.hidden_for(scope).await?;
        if hidden.contains(domain) {
            return Ok(None);
        }
        let Some(entry) = self.registered_domain_entries().shift_remove(domain) else {
            // A domain from a connected server: the skill it installed here.
            return Ok(self
                .connected_skills(scope, Some((domain, name)))
                .await
                .into_iter()
                .find(|s| s.name == name));
        };
        let holder = self.decision_holder(scope).await?;
        let decision = self
            .decisions_among(&holder, [(&domain.to_string(), &entry)])
            .await?
            .remove(domain);
        match skill_reach(decision.as_ref()) {
            SkillReach::Nothing => return Ok(None),
            SkillReach::Names(names) if !names.iter().any(|n| n == name) => return Ok(None),
            SkillReach::Names(_) | SkillReach::Everything => {}
        }
        let skills = self
            .domain_skills(
                domain,
                &entry,
                scope,
                &hidden,
                Some(vec![name.to_string()]),
                SkillFileBytes::Read,
                true,
                |s| selected_by(decision.as_ref(), s),
            )
            .await;
        Ok(Reading::Lenient
            .take(domain, skills)?
            .into_iter()
            .find(|s| s.name == name))
    }

    /// The skills of every domain `scope` may read, in registration order,
    /// with no decision filter. [`Engine::served_skills`] is the built-ins
    /// plus these, filtered by the decision before a shared name is weighed,
    /// so its domain skills can differ from these where a skill engram the
    /// decision leaves out shares a name with a folder skill. Part 3 uses it
    /// to check a take or skip and for the new-skill notice.
    pub async fn all_domain_skills(&self, scope: &Scope) -> Result<Vec<ServedSkill>> {
        let mut skills = Vec::new();
        let (hidden, domains) = self.skill_domains(scope).await?;
        for (domain, entry) in domains {
            let found = self
                .domain_skills(
                    &domain,
                    &entry,
                    scope,
                    &hidden,
                    None,
                    SkillFileBytes::Read,
                    true,
                    |_| true,
                )
                .await;
            skills.extend(Reading::Lenient.take(&domain, found)?);
        }
        Ok(skills)
    }

    /// The skills `audience` is served: the built-ins alone, or
    /// [`Engine::served_skills`] for the reader's scope inside the reader's
    /// read limit. The one rule both the serving surface (`caller_skills`)
    /// and a subscriber's fingerprint go by, so a subscriber is told about
    /// exactly the list it would be answered.
    pub async fn skills_for(&self, audience: &SkillAudience) -> Result<Vec<ServedSkill>> {
        self.skills_for_as(audience, SkillFileBytes::Read).await
    }

    /// [`Engine::skills_for`], with the skill engrams' files read or only
    /// their digests taken ([`SkillFileBytes`]).
    async fn skills_for_as(
        &self,
        audience: &SkillAudience,
        bytes: SkillFileBytes,
    ) -> Result<Vec<ServedSkill>> {
        match resolved(audience).await {
            None => Ok(built_in_skills()),
            Some(SkillReader { scope, limit }) => {
                crate::read_limit::within(
                    limit,
                    self.served_skills_as(&scope, bytes, Reading::Lenient),
                )
                .await
            }
        }
    }

    /// The reader `subject`'s list is computed for right now, `None` for the
    /// built-ins only. A pinned reader hides every domain it could not read
    /// when it subscribed, so a domain registered or renamed since is
    /// hidden too; a live one is derived again from its source.
    async fn reader_now(&self, subject: &SkillSubject) -> Option<SkillReader> {
        match subject {
            SkillSubject::Reader {
                reader,
                readable: None,
            } => Some((**reader).clone()),
            SkillSubject::Reader {
                reader,
                readable: Some(readable),
            } => {
                let mut limit = reader.limit.clone().unwrap_or_default();
                limit.hidden = self
                    .registered_domain_entries()
                    .into_keys()
                    .filter(|domain| !readable.contains(domain))
                    .collect();
                Some(SkillReader {
                    scope: reader.scope.clone(),
                    limit: Some(limit),
                })
            }
            SkillSubject::Live(source) => resolved(&source.audience().await).await,
        }
    }

    /// Register a subscription sink for `audience`, the skill list the caller
    /// is served ([`Engine::skills_for`]), seeded with that list's
    /// fingerprint, so a later change is compared against the list the caller
    /// had when it subscribed. `listen` calls this instead of
    /// [`ListSubscribers::register`]. A [`SkillAudience::BuiltInsOnly`] sink
    /// is registered without a subject: it hears a tool list change, never a
    /// skill change.
    ///
    /// A fixed reader with a read limit is pinned to the domains it may read
    /// now ([`SkillSubject::Reader`]): a domain registered later, or one
    /// renamed, stays hidden from it. A [`SkillAudience::Live`] one is
    /// derived again at every compute.
    ///
    /// The entry is in place before its seed is read, and the seed is read in
    /// an announce turn of its own, so no change is lost between the two: an
    /// announce before that turn leaves the entry alone, and the seed holds
    /// every change committed before it. The seed is computed exactly as
    /// [`Engine::announce_skills_changed`] recomputes it (inside
    /// [`crate::read_limit::lifted`]), so a limit the subscribing request ran
    /// under cannot make the first unrelated sync look like a change.
    pub async fn register_list_sink(
        &self,
        sink: Arc<dyn ToolListSink>,
        audience: impl Into<SkillAudience>,
    ) -> Subscriber {
        let subscribers = self.list_subscribers();
        let subject = match audience.into() {
            SkillAudience::BuiltInsOnly => return ListSubscribers::register(subscribers, sink),
            SkillAudience::Reader(reader) => {
                let readable = reader.limit.as_ref().map(|limit| {
                    self.registered_domain_entries()
                        .into_keys()
                        .filter(|domain| !limit.hidden.contains(domain))
                        .collect()
                });
                SkillSubject::Reader {
                    reader: Box::new(reader),
                    readable,
                }
            }
            SkillAudience::Live(source) => SkillSubject::Live(source),
        };
        let registered = ListSubscribers::register_seeding(subscribers, sink, subject.clone());
        let _turn = subscribers.announce_turn().await;
        let seed = crate::read_limit::lifted(async {
            let reader = self.reader_now(&subject).await;
            self.skills_fingerprint_of(reader).await
        })
        .await;
        subscribers.seed(registered.id(), seed);
        registered
    }

    /// For every subscriber told about skills, recompute the fingerprint of
    /// the skills its reader is served (once per distinct reader) and send
    /// `notifications/resources/list_changed` to the subscribers whose
    /// fingerprint moved. Does nothing while nobody listens. One announce
    /// runs at a time ([`ListSubscribers::announce_turn`]).
    ///
    /// Runs inside [`crate::read_limit::lifted`], so the limit of whoever
    /// triggered the announce (an unattended write through `sync_paths_as`)
    /// never narrows another subscriber's list; each reader's own limit,
    /// captured when it subscribed, is applied inside that. A reader whose
    /// list cannot be read is logged and left as it was, so it is compared
    /// again next time.
    ///
    /// Called at the end of a sync (a targeted pass only when one of its
    /// paths can move a skill), of a domain removal, of a provisioning
    /// decision, of a landed write, edit or save whose text before or after
    /// is a skill engram (`Engine::finish_skill_write`), of a skill
    /// engram's delete or move, and of a skill file upload or delete under
    /// `assets/skills/`. A review fold announces through its sync. Every
    /// other committed change that can move a skill reaches it through the
    /// skill watch ([`Engine::watch_skill_changes`]). A decision kept on an
    /// account is announced by the `provision` write that records it; a row
    /// changed in the auth store any other way is not. See the module doc for
    /// what it does not see.
    pub async fn announce_skills_changed(&self) {
        let subscribers = self.list_subscribers();
        if !subscribers.has_scoped() {
            return;
        }
        let turn = subscribers.announce_turn().await;
        let scoped = subscribers.scoped();
        let moved = crate::read_limit::lifted(async {
            // `Scope` has no `Hash`, so the distinct readers are kept in a list.
            let mut computed: Vec<(Option<SkillReader>, Option<String>)> = Vec::new();
            let mut moved = Vec::new();
            for (id, subject) in scoped {
                let reader = self.reader_now(&subject).await;
                let fingerprint = match computed.iter().find(|(r, _)| *r == reader) {
                    Some((_, fingerprint)) => fingerprint.clone(),
                    None => {
                        let fingerprint = self.skills_fingerprint_of(reader.clone()).await;
                        computed.push((reader, fingerprint.clone()));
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
        // Sent after the turn is let go: the lists are recorded, and a slow
        // peer (up to `SINK_SEND_TIMEOUT` each) holds up no other announce.
        drop(turn);
        if !moved.is_empty() {
            subscribers.notify_resource_list_changed(&moved).await;
        }
    }

    /// Start the skill watch for `engine`, once: a task that looks at every
    /// change the store commits (each one passes `Engine::announce`, and
    /// each domain file write, delete and move passes `after_asset_change`)
    /// and runs [`Engine::announce_skills_changed`] when one can move a
    /// skill list. This is the one place that hears the writers with no
    /// announce of their own: a split, the evolve and merge rewrites, an
    /// origin's convergence and an accepted share, an archive import, a
    /// transfer (a virtual domain's too), a live room's landing and a room's
    /// save into a draft. `listen` starts it with the first subscription;
    /// nothing is collected while nobody listens.
    ///
    /// The task waits until no change came for `SKILL_WATCH_QUIET`, so a
    /// write made of several steps (a rename moves the engram, then its
    /// files) is looked at once it is done, and the writers' own announces
    /// have usually told the subscriber already; the fingerprint then shows
    /// nothing moved. It holds the engine weakly and ends when the engine is
    /// dropped.
    pub fn watch_skill_changes(engine: &Arc<Engine>) {
        let subscribers = engine.list_subscribers().clone();
        if !subscribers.start_watch() {
            return;
        }
        let wake = subscribers.wake();
        drop(subscribers);
        let engine = Arc::downgrade(engine);
        tokio::spawn(async move {
            let mut known: HashMap<String, HashSet<String>> = HashMap::new();
            loop {
                wake.notified().await;
                // Quiet first: every change that comes within the window
                // restarts it.
                while tokio::time::timeout(SKILL_WATCH_QUIET, wake.notified())
                    .await
                    .is_ok()
                {}
                let Some(engine) = engine.upgrade() else {
                    return;
                };
                let changes = engine.list_subscribers().take_changes();
                if !changes.is_empty()
                    && boxed(|| engine.changes_move_skills(&changes, &mut known)).await
                {
                    boxed(|| engine.announce_skills_changed()).await;
                }
            }
        });
    }

    /// Hand a write, delete or move of the domain file `path` to the skill
    /// watch when it lies in a skill's folder. Not on the change bus: the
    /// writer announces its file there itself, or (a bulk write) not at all.
    pub(super) fn note_skill_file(&self, domain: &str, path: &str) {
        if !crystalline_core::skill_engram::is_skill_path(path) {
            return;
        }
        self.list_subscribers()
            .note_change(&crate::changes::Change::Engram(
                crate::changes::EngramChanged {
                    domain: domain.to_string(),
                    permalink: path.to_string(),
                    path: path.to_string(),
                    kind: crate::changes::ChangeKind::Files,
                    from: None,
                    checksum: None,
                    actor: None,
                    draft_of: None,
                    audience: None,
                },
            ));
    }

    /// Whether one of `changes` can move a skill list: a domain changed
    /// whole, a MANIFEST, a file in a skill's folder, an engram moved or
    /// deleted (a skill's served `SKILL.md` names the engrams it links by
    /// path, so moving one of those moves the skill), a draft, an engram
    /// that is a skill now or was one when the watch last looked (`known`,
    /// one indexed query per domain the batch names), any engram written in
    /// a domain that has skill engrams (a new engram, or a new title, can
    /// resolve a link a skill shows as written), and any engram in a domain
    /// the watch has not looked at yet (it may have been a skill).
    async fn changes_move_skills(
        &self,
        changes: &[crate::changes::Change],
        known: &mut HashMap<String, HashSet<String>>,
    ) -> bool {
        use crate::changes::{Change, ChangeKind};
        let mut asked: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut moves = false;
        for change in changes {
            match change {
                Change::Domain(_) => moves = true,
                Change::Reflection(_) => {}
                Change::Engram(engram) => {
                    let path = engram.path.as_str();
                    if engram.draft_of.is_some()
                        || path == "MANIFEST.md"
                        || crystalline_core::skill_engram::is_skill_path(path)
                        || matches!(engram.kind, ChangeKind::Moved | ChangeKind::Deleted)
                    {
                        moves = true;
                    } else if engram.kind != ChangeKind::Files {
                        asked.entry(engram.domain.as_str()).or_default().push(path);
                    }
                }
            }
        }
        let store = self.reader();
        for (domain, paths) in asked {
            let now: HashSet<String> = store
                .list_engrams(
                    domain,
                    None,
                    Some(crystalline_core::skill_engram::SKILL_TYPE),
                )
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|row| row.path)
                .collect();
            let before = known.insert(domain.to_string(), now);
            let now = &known[domain];
            let Some(before) = before else {
                moves = true;
                continue;
            };
            if !now.is_empty()
                || paths
                    .iter()
                    .any(|path| now.contains(*path) || before.contains(*path))
            {
                moves = true;
            }
        }
        moves
    }

    /// A stamp of every skill folder on disk: each registered file domain's
    /// skills roots and its `assets/skills/` folder, file by file (path,
    /// size, modification time), each domain's decision and the default its
    /// MANIFEST sets, and today's date
    /// (a skill engram whose `valid_to` passed at midnight leaves the list
    /// at the first full sync of the new day). Read from the
    /// file system's metadata only, no file is opened, so a full sync can
    /// tell cheaply whether a folder skill or a skill engram's file changed
    /// by hand.
    pub(super) async fn skill_folder_stamp(&self) -> u64 {
        let domains: Vec<(String, DomainEntry)> =
            self.registered_domain_entries().into_iter().collect();
        tokio::task::spawn_blocking(move || {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            crystalline_core::time::today_utc().hash(&mut hasher);
            for (domain, entry) in &domains {
                domain.hash(&mut hasher);
                // The default beside the stored decision: it decides for a
                // member with no row also where the machine decided.
                format!("{:?}", entry.provision).hash(&mut hasher);
                domain_default_allows(entry).hash(&mut hasher);
                let mut roots = skills_roots(domain, entry);
                if let Some(root) = entry.file_path() {
                    let assets = root.join("assets");
                    if let Ok(read) = std::fs::read_dir(&assets) {
                        roots.extend(
                            read.flatten()
                                .filter(|e| e.file_name().eq_ignore_ascii_case("skills"))
                                .map(|e| e.path()),
                        );
                    }
                }
                for root in roots {
                    stamp_tree(&root, &mut hasher);
                }
            }
            hasher.finish()
        })
        .await
        .unwrap_or_default()
    }

    /// The fingerprint of the skills `reader` is served (the built-ins only
    /// for `None`), or `None` (logged) when they cannot be read. A skill
    /// engram's files count by the digest their attachment rows record, so
    /// no file of one is read, but each is opened, so one serving cannot
    /// read leaves its skill out here too ([`SkillFileBytes::DigestsOnly`]);
    /// a folder skill is read from its folder, as serving reads it.
    async fn skills_fingerprint_of(&self, reader: Option<SkillReader>) -> Option<String> {
        let audience = reader.map_or(SkillAudience::BuiltInsOnly, SkillAudience::Reader);
        // Boxed: every write path that announces would otherwise carry the
        // whole skill read in its own future.
        match boxed(|| self.skills_for_as(&audience, SkillFileBytes::DigestsOnly)).await {
            Ok(skills) => Some(skills_fingerprint(&skills)),
            Err(e) => {
                tracing::warn!("reading the skills a subscriber is served failed: {e}");
                None
            }
        }
    }

    /// The skills one domain ships that `keep` keeps (the decision filter,
    /// or everything): its skill engrams first, sorted by name, then its
    /// folder skills, only the skills `only` names when it is given. The
    /// engrams are read through `scope`'s own view of the domain
    /// ([`DomainView::for_read`] with `hidden`, the caller's
    /// [`Engine::hidden_for`]), so in review mode the author is served her
    /// drafts and everybody else the team's text ([`Engine::engram_skills`]).
    /// `keep` runs before any shared name is weighed: between two skill
    /// engrams, and between a skill engram and a folder skill (the engram
    /// wins, logged once). So an optional engram the decision leaves out
    /// never hides a skill it serves. A virtual domain has skill
    /// engrams but no folder. `bytes` decides whether a skill engram's files
    /// are read ([`SkillFileBytes`]); without `with_folders` no folder skill
    /// is read. A domain whose skill engrams cannot be
    /// listed is an `Err` naming why, for [`Reading::take`].
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn domain_skills(
        &self,
        domain: &str,
        entry: &DomainEntry,
        scope: &Scope,
        hidden: &HashSet<String>,
        only: Option<Vec<String>>,
        bytes: SkillFileBytes,
        with_folders: bool,
        keep: impl Fn(&ServedSkill) -> bool + Sync,
    ) -> std::result::Result<Vec<ServedSkill>, String> {
        let view = DomainView::for_read(self, domain, hidden, scope)
            .map_err(|e| format!("reading the domain's skill engrams failed: {e}"))?;
        let mut skills: Vec<ServedSkill> =
            boxed(|| self.engram_skills(&view, only.as_deref(), &keep, bytes)).await?;
        // A folder skill never decides which skill engram is served, so a
        // caller that wants skill engrams alone skips the folder read.
        if entry.is_virtual() || !with_folders {
            return Ok(skills);
        }
        for folder in self.folder_skills(domain, entry, scope, only).await {
            if !keep(&folder) {
                continue;
            }
            match skills.iter().find(|engram| engram.name == folder.name) {
                Some(engram) => {
                    let at = match &engram.origin {
                        SkillOrigin::Engram { permalink, .. } => permalink.as_str(),
                        _ => engram.name.as_str(),
                    };
                    crate::warn_once::warn_once(&format!(
                        "domain `{domain}`: skill engram {at} and a folder skill share the name `{}`, so the skill engram is served",
                        folder.name
                    ));
                }
                None => skills.push(folder),
            }
        }
        Ok(skills)
    }

    /// A domain's folder skills, only the folders `only` names when it is
    /// given. A skills root outside the domain is left out unless the caller
    /// is the machine owner ([`owner_reads_everywhere`]; see the module
    /// doc), and a root that does not exist (yet) is skipped quietly. The
    /// folder read runs on the blocking pool, since it reads every file; a
    /// skill left out is logged once with its domain, not returned.
    async fn folder_skills(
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

    /// The domains `scope` may read, in registration order, with the set it
    /// may not read ([`Engine::hidden_for`]), which every view of them is
    /// built with.
    pub(super) async fn skill_domains(
        &self,
        scope: &Scope,
    ) -> Result<(HashSet<String>, Vec<(String, DomainEntry)>)> {
        let hidden = self.hidden_for(scope).await?;
        let domains = self
            .registered_domain_entries()
            .into_iter()
            .filter(|(name, _)| !hidden.contains(name))
            .collect();
        Ok((hidden, domains))
    }
}

/// `skill` with every file's digest set (`sha256:<hex>`, computed from the
/// bytes where the store gave none, as for the generated `SKILL.md`), and
/// its bytes kept only when `keep_bytes`.
fn with_digests(mut skill: ServedSkill, keep_bytes: bool) -> ServedSkill {
    for file in &mut skill.files {
        if file.sha256.is_none() {
            file.sha256 = Some(format!(
                "sha256:{}",
                crystalline_core::provision::sha256_hex(&file.bytes)
            ));
        }
        if !keep_bytes {
            file.bytes = Vec::new();
        }
    }
    skill
}

/// How long the skill watch waits with no new change before it looks at what
/// came ([`Engine::watch_skill_changes`]).
pub const SKILL_WATCH_QUIET: std::time::Duration = std::time::Duration::from_millis(150);

/// Hash every entry under `dir`, sorted, by path, size and modification
/// time. A folder that is not there hashes nothing.
fn stamp_tree(dir: &Path, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos());
                seen.push((entry.path(), meta.len(), modified));
            }
        }
    }
    seen.sort();
    seen.hash(hasher);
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

/// What a skill read does with a domain whose skill engrams cannot be
/// listed ([`Engine::domain_skills`]'s `Err`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// Serve none of the domain, with a warning: a skill list is never a
    /// refusal.
    Lenient,
    /// Fail the whole read: the listing for copies as files, where a domain
    /// read as empty would retire its copies.
    Strict,
}

impl Reading {
    /// Whether this read wants folder skills too: the listing for copies
    /// wants skill engrams alone (folder skills are copied from their
    /// folders).
    fn reads_folders(self) -> bool {
        self == Reading::Lenient
    }

    /// The domain's skills, or what this reading does with its failure.
    fn take(
        self,
        domain: &str,
        skills: std::result::Result<Vec<ServedSkill>, String>,
    ) -> Result<Vec<ServedSkill>> {
        match (skills, self) {
            (Ok(skills), _) => Ok(skills),
            (Err(reason), Reading::Lenient) => {
                tracing::warn!(domain, "{reason}");
                Ok(Vec::new())
            }
            (Err(reason), Reading::Strict) => Err(EngineError::Internal(format!(
                "domain `{domain}`: {reason}"
            ))),
        }
    }
}

/// The reader `audience` stands for, `None` for the built-ins only. A live
/// audience is asked once; a source that answers another live one is read
/// as the built-ins only, the safe side.
async fn resolved(audience: &SkillAudience) -> Option<SkillReader> {
    let audience = match audience {
        SkillAudience::Live(source) => source.audience().await,
        other => other.clone(),
    };
    match audience {
        SkillAudience::Reader(reader) => Some(reader),
        SkillAudience::BuiltInsOnly => None,
        SkillAudience::Live(_) => {
            tracing::debug!("a live skill audience answered another live one");
            None
        }
    }
}

/// The decision filter: an undecided domain serves none of its skills, a
/// decided one the skills its decision selects. The decision is the caller's
/// own, read once per call ([`Engine::decisions_among`]).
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
    fn only_the_listing_for_copies_fails_on_a_domain_it_cannot_read() {
        let failed = || Err("reading the domain's skill engrams failed: gone".to_string());
        assert_eq!(Reading::Lenient.take("lab", failed()).unwrap(), Vec::new());
        let err = Reading::Strict.take("lab", failed()).unwrap_err();
        assert!(err.to_string().contains("`lab`"), "{err}");
        assert_eq!(
            Reading::Strict.take("lab", Ok(Vec::new())).unwrap(),
            Vec::new()
        );
    }
}

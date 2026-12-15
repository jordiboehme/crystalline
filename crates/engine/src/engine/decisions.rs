//! Whose provisioning decision a caller goes by, and what that decision is.
//!
//! The holder follows the caller ([`DecisionHolder`]): this machine's
//! `config.yaml` for the machine's own callers, an admin and the agents an
//! admin made; the rows of one account for a member and the agents a member
//! made; nobody when no decision can apply. An engine with no accounts store
//! knows no account, so a member or an agent there holds no decision at all
//! (fail closed), while the machine's callers and an admin still read
//! `config.yaml`.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use crystalline_core::config::{DomainEntry, Provision};
use crystalline_core::manifest::ArtifactType;
use crystalline_core::provision::{
    ArtifactListing, ArtifactListingReport, EffectiveDecision, SelectionChange, SkillSighting,
    SkillSightings,
};
use crystalline_core::served_skill::{FolderSkillHead, folder_skill_heads_in, skills_roots};
use crystalline_core::skill_engram::{LinkAddresses, SKILL_TYPE, served_from_engram};

use super::skill_engrams::{engram_skill_files, probe_engram_skill_files};
use super::*;
use crate::scope::{DecisionHolder, Scope};

/// Why an agent cannot change a decision: it goes by its owner's. The
/// engine refuses an agent's decision with it, and the MCP `provision` tool
/// answers an agent with it before any other gate but read-only.
pub const AGENT_DECIDES_NOTHING: &str = "An agent uses its owner's provisioning decision and cannot change it. Its owner decides with provision allow, deny, take or skip.";

/// Why a connected machine's `provision apply` is not run on the server.
pub const REMOTE_APPLY_REFUSAL: &str = "provision apply installs on the machine that runs it: a connected machine applies on its own side, and this server's harnesses stay its admin's.";

/// Why a caller no decision applies to cannot record one.
const NOBODY_HOLDS_A_DECISION: &str = "There is no account here to keep this decision on.";

/// The decision `entry`'s domain runs on for an account whose row there is
/// `row`: `None` when it has none, `Some(None)` when its row cannot be read.
fn account_effective(row: Option<&Option<Provision>>, entry: &DomainEntry) -> EffectiveDecision {
    match row {
        Some(None) => EffectiveDecision::Undecided,
        Some(Some(decision)) => EffectiveDecision::of(Some(decision), entry),
        None => EffectiveDecision::of(None, entry),
    }
}

/// The notice a decision kept on `account` carries.
fn account_decision_notice(domain: &str, account: &str) -> String {
    format!(
        "Your decision on `{domain}` is kept on your account `{account}` on this server. It decides which of its skills this server gives you. Nothing is installed on this machine."
    )
}

impl Engine {
    /// Who holds the provisioning decision `scope` goes by. With an accounts
    /// store installed the store answers ([`crate::scope::DomainAccess::decision_holder`]);
    /// without one, [`Scope::Unrestricted`], [`Scope::Anonymous`],
    /// [`Scope::OpenTierIdentity`] and an admin read this machine's
    /// `config.yaml`, and everybody else holds no decision.
    pub async fn decision_holder(&self, scope: &Scope) -> Result<DecisionHolder> {
        if let Some(access) = self.domain_access.get() {
            return access
                .decision_holder(scope)
                .await
                .map_err(|e| EngineError::Internal(e.to_string()));
        }
        Ok(match scope {
            Scope::Unrestricted
            | Scope::Anonymous
            | Scope::OpenTierIdentity { .. }
            | Scope::User { admin: true, .. } => DecisionHolder::Machine,
            Scope::User { admin: false, .. } | Scope::Agent { .. } => DecisionHolder::Nobody,
        })
    }

    /// The decision each domain of `entries` runs on for `holder`, the
    /// default a domain's MANIFEST sets included ([`EffectiveDecision`]).
    /// For [`DecisionHolder::Machine`] the stored decisions are the entries'
    /// own (`config.yaml`), so a caller that serves from the same snapshot
    /// reads the configuration once and never weighs one entry against
    /// another copy's decision. An account's are its own rows, read once. A
    /// domain missing from the answer is undecided and serves no skill.
    ///
    /// For [`DecisionHolder::Nobody`] the answer is empty, whatever a
    /// MANIFEST allows: the default stands in for a person who made no
    /// decision, and nobody is no person.
    ///
    /// An account's answer never holds a virtual domain: no decision can be
    /// recorded there (`set_domain_provision` refuses it, and so does a
    /// decision on an account), so an account row that names one anyway
    /// (written before the domain turned virtual, or through a door that
    /// skips the check) is ignored. A member is then never served a virtual
    /// domain's skill engrams through a row the `provision` tool could not
    /// have written. The machine's decision there can only be written into
    /// `config.yaml` by hand, and it is kept as written.
    ///
    /// An account row that cannot be read is undecided and gets no default:
    /// the person did decide, perhaps to deny, so nothing may stand in for it.
    pub(crate) async fn effective_among<'a>(
        &self,
        holder: &DecisionHolder,
        entries: impl IntoIterator<Item = (&'a String, &'a DomainEntry)>,
    ) -> Result<HashMap<String, EffectiveDecision>> {
        match holder {
            DecisionHolder::Machine => Ok(entries
                .into_iter()
                .map(|(domain, entry)| (domain.clone(), EffectiveDecision::of_machine(entry)))
                .collect()),
            DecisionHolder::Account(account) => {
                let entries: Vec<(&String, &DomainEntry)> = entries
                    .into_iter()
                    .filter(|(_, entry)| !entry.is_virtual())
                    .collect();
                // An account holder comes only from an installed store.
                let Some(access) = self.domain_access.get() else {
                    return Ok(HashMap::new());
                };
                let rows = access
                    .provision_decisions(account)
                    .await
                    .map_err(|e| EngineError::Internal(e.to_string()))?;
                Ok(entries
                    .into_iter()
                    .map(|(domain, entry)| {
                        (domain.clone(), account_effective(rows.get(domain), entry))
                    })
                    .collect())
            }
            DecisionHolder::Nobody => Ok(HashMap::new()),
        }
    }

    /// [`Engine::effective_among`] for a caller that serves and does not ask
    /// whose decision it is: the decisions in force, without the undecided
    /// domains.
    pub(crate) async fn decisions_among<'a>(
        &self,
        holder: &DecisionHolder,
        entries: impl IntoIterator<Item = (&'a String, &'a DomainEntry)>,
    ) -> Result<HashMap<String, Provision>> {
        Ok(self
            .effective_among(holder, entries)
            .await?
            .into_iter()
            .filter_map(|(domain, effective)| Some((domain, effective.decision()?.clone())))
            .collect())
    }

    /// Whether `provision` has anything to decide about for `scope`: a
    /// domain `scope` may see, and that is not virtual (no decision can be
    /// recorded there), declares a `## Provisioning` section or holds a skill
    /// engram. A declaration in a domain `scope` may not see counts for
    /// nothing, so the answer never tells a caller that such a domain exists.
    /// Each domain's MANIFEST is read first, and only when none declares is
    /// the store probed, one `LIMIT 1` per domain at most, stopped at the
    /// first that answers yes. When the caller's hidden set cannot be read,
    /// nothing is offered (fail closed): the actions refuse with the
    /// nothing-declared answer and `status` still reads.
    pub async fn provisioning_offered(&self, scope: &Scope) -> bool {
        // The screens only: the unregistered half of `hidden_for` names index
        // rows of no registered domain, which this walk never meets, and
        // reading it would make the answer hang on the index.
        let Ok(hidden) = self.hidden_screens(scope).await else {
            return false;
        };
        let offered: Vec<(String, DomainEntry)> = self
            .registered_domain_entries()
            .into_iter()
            .filter(|(domain, entry)| !entry.is_virtual() && !hidden.contains(domain))
            .collect();
        if offered
            .iter()
            .any(|(_, entry)| crystalline_core::provision::domain_declares(entry))
        {
            return true;
        }
        // This machine's owner provisions from connected domains too: one
        // mounted from a connected server is offered (0.39.0).
        if matches!(scope, Scope::Unrestricted)
            && self
                .sources()
                .is_some_and(|set| !set.routing_table().mounts.is_empty())
        {
            return true;
        }
        let store = self.reader();
        for (domain, _) in &offered {
            if store
                .has_engram_of_type(domain, SKILL_TYPE)
                .await
                .unwrap_or(false)
            {
                return true;
            }
        }
        false
    }

    /// The skill engrams `domain` serves, as provisioning rows: kind
    /// [`ArtifactType::Skills`], key `skills/<name>`, `optional` from the
    /// frontmatter mark. The same engrams [`Engine::all_domain_skills`]
    /// lists for the domain (servable today, one per name, the smaller path
    /// winning a shared name), read through `scope`'s own view of it, sorted
    /// by key. Only the engram texts are read, never a file of a skill, so
    /// it is cheap enough for a session start. A domain `scope` may not see,
    /// or one that is not registered, lists nothing.
    ///
    /// Because no file is read, an engram that serving drops later for its
    /// files (over the skill limits, or a file that cannot be read) is still
    /// listed: a take of it succeeds and serves nothing until its files are
    /// fixed. This listing promises the names a decision may carry, not that
    /// each one is served.
    pub async fn skill_engram_listing(
        &self,
        domain: &str,
        scope: &Scope,
    ) -> Result<Vec<ArtifactListing>> {
        let hidden = self.hidden_for(scope).await?;
        self.skill_engram_listing_among(domain, scope, &hidden)
            .await
    }

    /// [`Engine::skill_engram_listing`] for a caller that already holds its
    /// hidden set.
    async fn skill_engram_listing_among(
        &self,
        domain: &str,
        scope: &Scope,
        hidden: &HashSet<String>,
    ) -> Result<Vec<ArtifactListing>> {
        let mut rows: BTreeMap<String, ArtifactListing> = BTreeMap::new();
        // The smaller path wins a shared name, as serving decides it.
        for row in self.skill_engram_rows(domain, scope, hidden).await? {
            rows.entry(row.key.clone())
                .or_insert_with(|| ArtifactListing {
                    kind: ArtifactType::Skills,
                    key: row.key,
                    name: row.name,
                    optional: row.optional,
                });
        }
        Ok(rows.into_values().collect())
    }

    /// Every skill engram `domain` serves today through `scope`'s view, in
    /// path order, a shared name once per engram: what serving weighs
    /// before the decision filter and the clash. Only the engram texts are
    /// read, never a file of a skill. A domain `scope` may not see, or one
    /// that is not registered, has none.
    async fn skill_engram_rows(
        &self,
        domain: &str,
        scope: &Scope,
        hidden: &HashSet<String>,
    ) -> Result<Vec<SkillEngramRow>> {
        let Ok(view) = DomainView::for_read(self, domain, hidden, scope) else {
            return Ok(Vec::new());
        };
        self.skill_engram_rows_in(&view).await
    }

    /// [`Engine::skill_engram_rows`] through a view the caller holds.
    async fn skill_engram_rows_in(&self, view: &DomainView<'_>) -> Result<Vec<SkillEngramRow>> {
        let domain = view.domain();
        let mut found = self.skill_engrams_in(view).await?;
        found.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        let today = crystalline_core::time::today_utc();
        let mut rows = Vec::new();
        for (_, skill) in found {
            if !skill.is_servable(today) {
                continue;
            }
            let Some(name) = skill.name.clone() else {
                continue;
            };
            // The decision filter reads a probe without files; the rows
            // read the same one, so the two never disagree on a mark.
            let probe = served_from_engram(
                domain,
                &skill,
                skill.skill_md(domain, &LinkAddresses::new()),
                Vec::new(),
            );
            rows.push(SkillEngramRow {
                key: probe.provision_key(),
                name,
                optional: probe.is_optional(),
                author: skill.author,
            });
        }
        Ok(rows)
    }

    /// Every domain this server's machine decision covers and every domain
    /// skill in them, with `served` from the Machine decision, one sighting
    /// per domain and name. Built-ins excluded. The new-skill notice at
    /// session start asks for it through the control socket, so it reads no
    /// skill file but a folder skill's `SKILL.md` (for its name, description
    /// and mark, the checks serving makes before it reads the rest), the
    /// skill engram texts and the attachment rows of a domain with a
    /// selected skill engram (their recorded sizes, no bytes); that
    /// engram's own files are opened, never read.
    ///
    /// Read as [`Scope::Unrestricted`] outside any read limit, over every
    /// registered domain that is not virtual (a virtual domain cannot carry
    /// a decision, so it serves no domain skill) and that no connected
    /// server shadows. A shared name is weighed as serving weighs it
    /// (`domain_skills`, `engram_skills`): the decision first, then the
    /// selected skill engram at the smallest path, which is served unless
    /// its files break the skill limits by their recorded sizes; only when
    /// no skill engram is served is a selected folder skill. The author is
    /// the served engram's `generated.by`; a served folder skill has none.
    /// A sighting nothing serves names the first engram's author, if any;
    /// no notice reads it.
    ///
    /// A selected skill engram's files are opened, not read, and held to
    /// the skill limits by their size on disk, as the skill list's
    /// fingerprint holds them (`probe_engram_skill_files`), so one whose
    /// file serving cannot open is sighted as not served. The
    /// one difference to serving left: an error that shows only while a
    /// file's bytes are read, after an open that worked.
    ///
    /// A read error in one domain (its view, its engram texts, its
    /// attachment rows, a skills root or a `SKILL.md` that cannot be read)
    /// leaves that domain out whole, in neither `domains` nor `skills`, with
    /// a warning logged once: a part of a domain would record too little as
    /// seen, and the rest would read as new later. Every other domain is
    /// listed. Only a failure to read which domains this server serves
    /// fails the whole listing.
    pub async fn skill_sightings(&self) -> Result<SkillSightings> {
        crate::read_limit::lifted(self.skill_sightings_unlimited()).await
    }

    async fn skill_sightings_unlimited(&self) -> Result<SkillSightings> {
        let scope = Scope::Unrestricted;
        let hidden = self.hidden_for(&scope).await?;
        let entries: Vec<(String, DomainEntry)> = self
            .registered_domain_entries()
            .into_iter()
            .filter(|(domain, entry)| !entry.is_virtual() && !hidden.contains(domain))
            .collect();
        let decisions = self
            .decisions_among(
                &DecisionHolder::Machine,
                entries.iter().map(|(d, e)| (d, e)),
            )
            .await?;
        // The machine owner, outside any limit, reads every skills root
        // wherever it lies, as `folder_skills` does for it.
        let roots: Vec<(String, DomainEntry)> = entries.clone();
        let folders: Vec<std::result::Result<Vec<FolderSkillHead>, String>> =
            tokio::task::spawn_blocking(move || {
                roots
                    .iter()
                    .map(|(domain, entry)| {
                        let roots: Vec<PathBuf> = skills_roots(domain, entry)
                            .into_iter()
                            .filter(|root| root.exists())
                            .collect();
                        folder_skill_heads_in(domain, &roots)
                    })
                    .collect()
            })
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))?;

        let mut sightings = SkillSightings::default();
        for ((domain, _), folders) in entries.iter().zip(folders) {
            let found = match folders {
                Ok(folders) => {
                    self.domain_sightings(domain, decisions.get(domain), &hidden, &folders)
                        .await
                }
                Err(e) => Err(EngineError::Internal(e)),
            };
            match found {
                Ok(skills) => {
                    sightings.domains.push(domain.clone());
                    sightings.skills.extend(skills);
                }
                // Left out whole, so nothing of it is recorded as seen; a
                // domain seen before loses nothing (the seen list only
                // grows), and one never seen is seeded silently once it
                // reads again.
                Err(e) => crate::warn_once::warn_once(&format!(
                    "the new-skill notice leaves out domain `{domain}`, as its skills cannot be listed: {e}"
                )),
            }
        }
        Ok(sightings)
    }

    /// The sightings of one domain for [`Engine::skill_sightings`]: every
    /// skill engram and folder skill (`folders`, its folder skill heads) of
    /// it, one per name, with `served` from the machine's `decision`. Any
    /// read error is an error for this domain alone.
    async fn domain_sightings(
        &self,
        domain: &str,
        decision: Option<&Provision>,
        hidden: &HashSet<String>,
        folders: &[FolderSkillHead],
    ) -> Result<Vec<SkillSighting>> {
        let selects =
            |key: &str, optional: bool| decision.is_some_and(|p| p.selects(key, optional));
        let view = DomainView::for_read(self, domain, hidden, &Scope::Unrestricted)?;
        let engrams = self.skill_engram_rows_in(&view).await?;
        // The rows' recorded sizes, read once and only when a selected
        // skill engram needs its limits checked.
        let mut attachments = None;
        let names: BTreeSet<&str> = folders
            .iter()
            .map(|f| f.name.as_str())
            .chain(engrams.iter().map(|r| r.name.as_str()))
            .collect();
        let mut sightings = Vec::with_capacity(names.len());
        for name in names {
            let mut named = engrams.iter().filter(|r| r.name == name);
            let served_engram = match named.clone().find(|r| selects(&r.key, r.optional)) {
                Some(row) => {
                    if attachments.is_none() {
                        attachments = Some(view.attachments().await?);
                    }
                    let rows = attachments.as_deref().unwrap_or_default();
                    // Serving's own checks before and at the read: the
                    // limits by the recorded sizes, then every file opened
                    // (not read) and held to the limits by its size on disk.
                    let servable = match engram_skill_files(name, rows) {
                        Ok(own) => probe_engram_skill_files(&view, &own).await.is_ok(),
                        Err(_) => false,
                    };
                    servable.then_some(row)
                }
                None => None,
            };
            let folder_served = served_engram.is_none()
                && folders
                    .iter()
                    .find(|f| f.name == name)
                    .is_some_and(|f| selects(&f.provision_key(), f.optional));
            let author = match served_engram {
                Some(row) => row.author.clone(),
                None if folder_served => None,
                None => named.next().and_then(|row| row.author.clone()),
            };
            sightings.push(SkillSighting {
                domain: domain.to_string(),
                name: name.to_string(),
                author,
                served: served_engram.is_some() || folder_served,
            });
        }
        Ok(sightings)
    }

    /// What a decision about `domain` can name: the folder listing
    /// ([`decision_listing`]) and the domain's skill engrams
    /// ([`Engine::skill_engram_listing`]). Where a skill engram and a folder
    /// skill share a key both rows stay: the decision filter runs before the
    /// clash is weighed (`domain_skills`), so which of the two is served
    /// depends on the decision, and `take` and `skip` weigh both marks
    /// (`change_selection` records a take when either row is optional and a
    /// skip when either is required). A write refuses such a clash, but one
    /// can still arrive through a folder skill added on disk or a sync.
    /// `deny` reads no listing and a virtual domain is refused before its
    /// listing matters.
    pub(super) async fn decision_listing_with_engrams(
        &self,
        domain: &str,
        entry: &DomainEntry,
        change: SelectionChange,
        scope: &Scope,
        hidden: &HashSet<String>,
    ) -> Result<ArtifactListingReport> {
        let listing = decision_listing(domain, Some(entry), change);
        if change == SelectionChange::Deny || entry.is_virtual() {
            return Ok(listing);
        }
        let engrams = self
            .skill_engram_listing_among(domain, scope, hidden)
            .await?;
        Ok(with_skill_engrams(listing, engrams))
    }

    /// Record `action`, a decision, on `account`'s own rows: nothing is
    /// written to `config.yaml` and nothing is installed or removed on this
    /// machine. The answer has the shape of a decision on the machine, with
    /// no harness and one notice that says where the decision is kept. The
    /// caller has checked that the instance takes writes.
    ///
    /// Unlike the machine, a member may decide on a domain defined by an
    /// environment variable: the machine is refused there only because
    /// `config.yaml` cannot keep the decision, and an account row can, so
    /// the member is then served that domain's skills.
    ///
    /// A change starts from the decision the domain runs on, so on a domain
    /// whose MANIFEST sets the default a skip keeps the rest.
    ///
    /// The read of the current decision and the write of the new one run
    /// under one lock per account, so two decisions of one account on this
    /// server cannot lose one another.
    pub(super) async fn provision_for_account(
        &self,
        action: &ProvisionAction,
        scope: &Scope,
        account: &str,
        hidden: &HashSet<String>,
    ) -> Result<Value> {
        let (domain, change, names) = action
            .decision()
            .expect("only a decision is recorded on an account");
        // The same order of refusals as the machine's: a hidden name reads
        // like an unknown one before anything describes the domain.
        let entry = self.domain_entry_scoped(domain, hidden)?;
        if entry.is_virtual() {
            return Err(virtual_decision_refusal(domain));
        }
        let access = self
            .domain_access
            .get()
            .expect("an account holds a decision only where an accounts store is installed");
        let listing = self
            .decision_listing_with_engrams(domain, &entry, change, scope, hidden)
            .await?;
        // A key no file path takes, in the map of the per-file write locks,
        // so an unused entry is pruned like theirs.
        let lock = self
            .write_locks
            .lock()
            .unwrap()
            .get(&format!("\0provision\0{account}"));
        let guard = lock.lock_owned().await;
        let rows = access
            .provision_decisions(account)
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        let current = account_effective(rows.get(domain), &entry);
        let outcome = crystalline_core::provision::change_selection(
            domain,
            current.decision(),
            change,
            names,
            &listing.artifacts,
            &listing.present_kinds,
        )
        .map_err(EngineError::Invalid)?;
        access
            .set_provision_decision(account, domain, &outcome.decision)
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        drop(guard);
        self.announce_skills_changed().await;
        let mut value = json!({
            "pending": [],
            "harnesses": [],
            "notices": [account_decision_notice(domain, account)],
        });
        decorate_decision(&mut value, domain, &outcome, DecisionStore::Account);
        Ok(value)
    }

    /// `provision` for a connected machine signed in as `account`: the
    /// decision is always the account's own, kept on its rows here, whatever
    /// role the account has, because the machine that asked installs what it
    /// admits on its own side and this server's `config.yaml` and harnesses
    /// stay the admin's. `Status` reports the account's decisions, the
    /// MANIFEST default included, and no harness; a decision is recorded on
    /// the account and installs nothing here. `Apply` is refused: the
    /// machine that asked applies on its own side.
    pub async fn provision_on_account(
        &self,
        action: &ProvisionAction,
        scope: &Scope,
        account: &str,
    ) -> Result<Value> {
        let hidden = self.hidden_for(scope).await?;
        match action {
            ProvisionAction::Status => {
                let receipt_path = crystalline_core::provision::receipt_path()
                    .map_err(|e| EngineError::Internal(e.to_string()))?;
                self.provision_status_for(
                    scope,
                    &DecisionHolder::Account(account.to_string()),
                    &hidden,
                    &receipt_path,
                    &HashSet::new(),
                )
                .await
            }
            ProvisionAction::Apply => Err(EngineError::Invalid(REMOTE_APPLY_REFUSAL.to_string())),
            _ => {
                if self.domain_access.get().is_none() {
                    return Err(Self::nobody_decision_refusal());
                }
                if self.read_only {
                    return Err(EngineError::ReadOnly);
                }
                self.provision_for_account(action, scope, account, &hidden)
                    .await
            }
        }
    }

    /// The domains `account` has not decided on that ship artifacts and
    /// whose MANIFEST sets no default, among those `scope` may see, by this
    /// server's names: what a connected machine's session start names as
    /// undecided. Empty on any failure: a hook answer never fails on it.
    pub async fn undecided_for_account(&self, scope: &Scope, account: &str) -> Vec<String> {
        match self
            .provision_on_account(&ProvisionAction::Status, scope, account)
            .await
        {
            Ok(status) => status["pending"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| row["domain"].as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            Err(e) => {
                tracing::debug!("the undecided domains were left out: {e}");
                Vec::new()
            }
        }
    }

    /// The status report for a caller whose decisions are not this
    /// machine's: the domains it may see, each with the holder's own
    /// decision (undecided when it keeps none), and no harness, since its
    /// decisions install nothing here.
    ///
    /// The decisions are the ones serving reads ([`Engine::effective_among`]),
    /// so an account row on a virtual domain shows as no decision, as it
    /// serves nothing. An account may decide on an env-defined domain, where
    /// the machine cannot, so such a domain is pending for it like any other;
    /// for [`DecisionHolder::Nobody`] it stays out of `pending` as for the
    /// machine.
    pub(super) async fn provision_status_for(
        &self,
        scope: &Scope,
        holder: &DecisionHolder,
        hidden: &HashSet<String>,
        receipt_path: &Path,
        env_domains: &HashSet<&str>,
    ) -> Result<Value> {
        let mut config = self.config.read().unwrap().clone();
        config.domains.retain(|name, _| !hidden.contains(name));
        let decisions = self.effective_among(holder, config.domains.iter()).await?;
        let no_env_domains = HashSet::new();
        let env_domains = match holder {
            DecisionHolder::Account(_) => &no_env_domains,
            DecisionHolder::Machine | DecisionHolder::Nobody => env_domains,
        };
        // No harness is counted for an account, so no skill engram either.
        let mut report = crystalline_core::provision::status_among(
            &config,
            &decisions,
            receipt_path,
            &[],
            &[],
            &crystalline_core::provision::EngramSkills::Unknown,
            env_domains,
        )
        .map_err(|e| EngineError::Internal(e.to_string()))?;
        self.keep_skill_engrams_fresh(&mut report, scope, hidden)
            .await;
        Ok(status_report_json(&report))
    }

    /// Take every skill engram key out of the `stale` lists of `report`. The
    /// status scan sees folders only, so a taken skill engram would read as
    /// a name the domain no longer ships, with advice to drop it. Only a
    /// domain with a stale `skills/` name is asked, through
    /// [`Engine::skill_engram_listing`], which reads no skill file. A domain
    /// whose skill engrams cannot be read keeps its list as the scan gave
    /// it, with a warning in the log: status never fails on the index.
    pub(super) async fn keep_skill_engrams_fresh(
        &self,
        report: &mut crystalline_core::provision::StatusReport,
        scope: &Scope,
        hidden: &HashSet<String>,
    ) {
        for status in &mut report.domains {
            if !status.stale.iter().any(|name| name.starts_with("skills/")) {
                continue;
            }
            match self
                .skill_engram_listing_among(&status.domain, scope, hidden)
                .await
            {
                Ok(engrams) => status
                    .stale
                    .retain(|name| !engrams.iter().any(|row| &row.key == name)),
                Err(e) => tracing::warn!(
                    domain = status.domain.as_str(),
                    "reading the skill engrams for provision status failed, so its stale list is kept as the folders give it: {e}"
                ),
            }
        }
    }

    /// The refusal of a decision from an agent: it never changes one.
    pub(super) fn agent_decision_refusal() -> EngineError {
        EngineError::Forbidden(AGENT_DECIDES_NOTHING.to_string())
    }

    /// The refusal of a decision from a caller no decision applies to: there
    /// is nowhere to keep it.
    pub(super) fn nobody_decision_refusal() -> EngineError {
        EngineError::Forbidden(NOBODY_HOLDS_A_DECISION.to_string())
    }
}

/// One skill engram as [`Engine::skill_engram_rows`] lists it.
struct SkillEngramRow {
    /// `skills/<name>`.
    key: String,
    name: String,
    /// The frontmatter mark, read as the decision filter reads it.
    optional: bool,
    /// Frontmatter `generated.by`.
    author: Option<String>,
}

/// `listing` with the skill engram rows added, the skills first and sorted
/// by key as [`crystalline_core::provision::list_artifacts`] sorts them. A
/// key a folder row carries too keeps both rows (see
/// [`Engine::decision_listing_with_engrams`]). [`ArtifactType::Skills`]
/// joins `present_kinds` when a row was added.
fn with_skill_engrams(
    mut listing: ArtifactListingReport,
    engrams: Vec<ArtifactListing>,
) -> ArtifactListingReport {
    if engrams.is_empty() {
        return listing;
    }
    listing.artifacts.extend(engrams);
    // Skills come first in kind order, so the skill rows sort to the front.
    let (mut skills, others): (Vec<_>, Vec<_>) = listing
        .artifacts
        .into_iter()
        .partition(|a| a.kind == ArtifactType::Skills);
    skills.sort_by(|a, b| a.key.cmp(&b.key));
    skills.extend(others);
    listing.artifacts = skills;
    if !listing.present_kinds.contains(&ArtifactType::Skills) {
        listing.present_kinds.insert(0, ArtifactType::Skills);
    }
    listing
}

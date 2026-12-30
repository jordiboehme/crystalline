//! A pact's `## Covers` (design 3): the folders of other domains an
//! owner-private Reflection reflects. Each covered engram no page cites is
//! part of an `unreflected` item, as the domain's own engrams are, with the
//! folder written `<shown domain>/<first segment>` so dismiss and undismiss
//! address it. A covered local domain is read from the index; a covered
//! mounted domain from the answer its server gave to the one facts call of
//! the build, and only in a build that asks the servers.
//!
//! A server that did not answer, or cut its answer short, changes none of
//! its folders' items in that build: they are left out (no new item, no
//! new version, every dismissal kept) and the build says why in one note.

use std::collections::{BTreeMap, HashSet};

use crystalline_core::reflection as r;
use crystalline_core::time::Stamp;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde_json::json;

use crystalline_remote::RemoteFailure;

use super::super::personal::{MountedKey, RemoteFacts, unanswered_dismiss};
use super::super::reflection::EngramFact;
use super::{Item, item_basis, secs_since_epoch};
use crate::engine::{Engine, Result};
use crate::scope::Scope;

/// What a build reads for the pact's `## Covers`.
#[derive(Debug, Default)]
pub(super) struct CoverPlan {
    /// Per covered local domain, by its local name: the globs.
    pub(super) local: BTreeMap<String, Vec<String>>,
    /// Per covered mounted domain: the name the pact gives it and the globs.
    pub(super) mounted: BTreeMap<MountedKey, (String, Vec<String>)>,
    /// One sentence per name the pact covers that names no domain here.
    pub(super) notes: Vec<String>,
}

impl CoverPlan {
    /// The folder globs to ask each mounted domain's server for.
    pub(super) fn folders(&self) -> impl Iterator<Item = (&MountedKey, &Vec<String>)> {
        self.mounted.iter().map(|(key, (_, globs))| (key, globs))
    }
}

/// The engrams of a covered domain the pages already cite: by local domain
/// name, and by mounted domain.
#[derive(Debug, Default)]
pub(super) struct CoverCited {
    pub(super) local: HashSet<(String, String)>,
    pub(super) mounted: HashSet<(MountedKey, String)>,
}

/// A covered mounted domain whose folders this build could not read.
#[derive(Debug, Clone)]
pub(super) struct CoverGap {
    /// The name the pact gives the mounted domain.
    shown: String,
    why: GapWhy,
}

#[derive(Debug, Clone)]
enum GapWhy {
    /// Its server, by its source name, did not answer.
    Unanswered(String, RemoteFailure),
    /// Its answer was cut short.
    Cut,
}

impl CoverGap {
    /// Whether `folder` (`<shown>/<folder>`) is one of its folders.
    pub(super) fn holds(&self, folder: &str) -> bool {
        folder
            .split_once('/')
            .is_some_and(|(name, _)| name == self.shown)
    }

    /// Why a dismiss of `folder` dismisses nothing.
    pub(super) fn dismiss_refusal(&self, folder: &str) -> String {
        match &self.why {
            GapWhy::Unanswered(source, failure) => unanswered_dismiss(source, failure),
            GapWhy::Cut => {
                format!("{folder} has more engrams than one answer holds; nothing is dismissed")
            }
        }
    }
}

/// A covered domain name that is neither a mount nor a domain here.
fn not_connected(name: &str) -> String {
    format!("{name} is not connected")
}

/// The note for a covered glob whose server cut its answer short.
fn cut_folder(shown: &str, glob: &str) -> String {
    format!(
        "{shown}/{glob} has more engrams than one answer holds; its unreflected items are not complete. Name a narrower folder in ## Covers."
    )
}

/// `globs` compiled as the server compiles a `folders` glob; a glob that
/// does not compile is left out (`covers_globs` already skipped those).
fn glob_set(globs: &[String]) -> GlobSet {
    let mut set = GlobSetBuilder::new();
    for glob in globs {
        if let Ok(glob) = GlobBuilder::new(glob).literal_separator(true).build() {
            set.add(glob);
        }
    }
    set.build().unwrap_or_else(|_| GlobSet::empty())
}

impl Engine {
    /// Sort the pact's `covers` of `domain`'s Reflection into what a build
    /// by `scope` reads. A mounted name (it wins over a local copy it
    /// shadows) is read only when `ask_mounts`; a local domain only when
    /// `scope` may read it. A local domain `scope` may not read is skipped
    /// with no item and no note, so nothing names it. A name that is
    /// neither a mount nor a domain here gets one note, "<name> is not
    /// connected", when `say_unknown` (the caller sees the connected
    /// domains). The two are therefore told apart: a caller that may not
    /// read a domain (a run's read limit) learns that a name it cannot see
    /// is not unknown here, but never what that domain holds.
    pub(super) async fn cover_plan(
        &self,
        domain: &str,
        covers: &[r::CoverGlob],
        scope: &Scope,
        ask_mounts: bool,
        say_unknown: bool,
    ) -> Result<CoverPlan> {
        let mut plan = CoverPlan::default();
        if covers.is_empty() {
            return Ok(plan);
        }
        let table = self.name_table_now().await;
        let hidden = self.hidden_for(scope).await?;
        for cover in covers {
            if let Some(key) = self.mounted_key(&cover.domain) {
                // A run reads only the mounted domains its limit admits.
                if ask_mounts && self.mount_admitted(&key) {
                    plan.mounted
                        .entry(key)
                        .or_insert_with(|| (cover.domain.clone(), Vec::new()))
                        .1
                        .push(cover.glob.clone());
                }
                continue;
            }
            match table.resolve(&cover.domain) {
                Some(local) if self.knows_domain(local) => {
                    // The domain's own engrams are its own items already.
                    if local == domain || hidden.contains(local) {
                        continue;
                    }
                    plan.local
                        .entry(local.to_string())
                        .or_default()
                        .push(cover.glob.clone());
                }
                _ => {
                    let note = not_connected(&cover.domain);
                    if say_unknown && !plan.notes.contains(&note) {
                        plan.notes.push(note);
                    }
                }
            }
        }
        Ok(plan)
    }

    /// The `unreflected` items of the covered folders of `domain`'s
    /// Reflection: per folder the covered engrams no page cites, as the
    /// domain's own folders get them. A dismissal whose version is the
    /// folder's now leaves the item out and is pushed to `dismissed`. A
    /// mounted domain whose server did not answer (or that `remote` lacks)
    /// gives no item; one whose answer was cut gives none either, and a
    /// note per glob in `notes`. The ages are taken at `now`, as those of
    /// the other items.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn cover_items(
        &self,
        domain: &str,
        plan: &CoverPlan,
        remote: Option<&RemoteFacts>,
        cited: &CoverCited,
        dismissals: &[crystalline_index::ReflectionDismissal],
        dismissed: &mut Vec<crystalline_index::ReflectionDismissal>,
        notes: &mut Vec<String>,
        gaps: &mut Vec<CoverGap>,
        now: Stamp,
    ) -> Result<Vec<Item>> {
        notes.extend(plan.notes.iter().cloned());
        let mut local_facts: Vec<(String, BTreeMap<String, EngramFact>)> = Vec::new();
        for (local, globs) in &plan.local {
            let Some(id) = self.reader().domain_id(local).await? else {
                continue;
            };
            let set = glob_set(globs);
            let facts: BTreeMap<String, EngramFact> = self
                .engram_facts(id, local)
                .await?
                .into_iter()
                .filter(|(permalink, _)| {
                    set.is_match(permalink)
                        && !cited.local.contains(&(local.clone(), permalink.clone()))
                })
                .collect();
            local_facts.push((local.clone(), facts));
        }
        // Per folder as shown: the covered engrams no page cites, by how
        // they are shown.
        let mut folders: BTreeMap<String, BTreeMap<String, &EngramFact>> = BTreeMap::new();
        for (local, facts) in &local_facts {
            for fact in facts.values() {
                file_fact(&mut folders, local, fact);
            }
        }
        for (key, (shown, globs)) in &plan.mounted {
            let Some(remote) = remote else {
                continue;
            };
            if remote.truncated.contains_key(key) {
                for glob in globs {
                    notes.push(cut_folder(shown, glob));
                }
                gaps.push(CoverGap {
                    shown: shown.clone(),
                    why: GapWhy::Cut,
                });
                continue;
            }
            let facts = match remote.facts.get(key) {
                Some(Some(facts)) => facts,
                // Not answered: the server's note says so already. Gone
                // since the plan was made: say it is not connected.
                Some(None) if let Some((source, failure)) = remote.failures.get(key) => {
                    gaps.push(CoverGap {
                        shown: shown.clone(),
                        why: GapWhy::Unanswered(source.clone(), failure.clone()),
                    });
                    continue;
                }
                _ => {
                    let note = not_connected(shown);
                    if !notes.contains(&note) {
                        notes.push(note);
                    }
                    continue;
                }
            };
            let set = glob_set(globs);
            for (permalink, fact) in facts {
                if set.is_match(permalink)
                    && !cited.mounted.contains(&(key.clone(), permalink.clone()))
                {
                    file_fact(&mut folders, shown, fact);
                }
            }
        }
        let mut items = Vec::new();
        for (folder, engrams) in folders {
            let shown: Vec<&str> = engrams.keys().map(String::as_str).collect();
            let oldest = engrams
                .values()
                .map(|f| secs_since_epoch(f.mtime, now))
                .max()
                .unwrap_or(0);
            let basis = item_basis(shown.iter().copied());
            if let Some(dismissal) = dismissals
                .iter()
                .find(|d| d.folder == folder && d.version == basis)
            {
                dismissed.push(dismissal.clone());
                continue;
            }
            items.push(Item {
                kind: "update",
                what: "unreflected",
                domain: domain.to_string(),
                path: String::new(),
                section: None,
                heading: String::new(),
                age_secs: oldest,
                extra: json!({
                    "folder": folder,
                    "count": shown.len(),
                    "engrams": shown.iter().take(10).collect::<Vec<_>>(),
                    "version": basis,
                }),
                basis,
            });
        }
        Ok(items)
    }
}

/// File `fact` of the covered domain shown as `shown` under its folder,
/// unless it is the MANIFEST or retired.
fn file_fact<'a>(
    folders: &mut BTreeMap<String, BTreeMap<String, &'a EngramFact>>,
    shown: &str,
    fact: &'a EngramFact,
) {
    if fact.permalink == "manifest"
        || crystalline_index::is_retired_status(&fact.status.to_lowercase())
    {
        return;
    }
    let segment = fact.permalink.split_once('/').map(|(f, _)| f).unwrap_or("");
    folders
        .entry(format!("{shown}/{segment}"))
        .or_default()
        .insert(format!("{shown}/{}", fact.permalink), fact);
}

//! Making this server the Reflection home of a connected domain: the durable
//! record of a takeover ([`Takeover`]) and the one commit that names the new
//! home in the domain's MANIFEST ([`change_home`]). A move of the evolve home
//! alone has the same record and the same commit; [`HomeKey`] says which of
//! the two homes moves.
//!
//! The record lives beside the origin state and is saved before the step it
//! names, so a restart finds where the takeover stood. The branch name is
//! part of it for the same reason: the caller makes one with
//! [`takeover_branch`] and saves it, and a [`change_home`] called again with
//! that name finds its own branch and pull request instead of making new
//! ones.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::RemoteError;
use crate::provider::{HeadProbe, OriginSpec, ProposalRequest, Provider, TreeWrite};
use crate::reflections_backup::BACKUP_BRANCH;

/// The schema version this build writes ([`Takeover::v`]).
pub const TAKEOVER_VERSION: u32 = 1;

/// Which home of a domain moves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeKey {
    /// The home of its Reflection: a takeover.
    #[default]
    Reflection,
    /// The home of its scheduled evolve runs, alone.
    Evolve,
}

impl HomeKey {
    /// Every key, the Reflection's first.
    pub const ALL: [HomeKey; 2] = [HomeKey::Reflection, HomeKey::Evolve];

    /// The MANIFEST key that names this home.
    pub fn manifest_key(self) -> &'static str {
        match self {
            HomeKey::Reflection => crystalline_core::REFLECTION_HOME_KEY,
            HomeKey::Evolve => crystalline_core::EVOLVE_HOME_KEY,
        }
    }

    /// The home the MANIFEST text `manifest` names, `None` without a valid
    /// one.
    pub fn home_of(self, manifest: &str) -> Option<String> {
        match self {
            HomeKey::Reflection => {
                let engram = crystalline_core::parse_engram(manifest).ok()?;
                crystalline_core::Manifest::from_engram(&engram, manifest)
                    .reflection_home()
                    .map(str::to_string)
            }
            HomeKey::Evolve => crystalline_core::evolve_home_of_source(manifest),
        }
    }

    fn is_reflection(&self) -> bool {
        *self == HomeKey::Reflection
    }

    /// The file of the domain's last record.
    fn state_file(self) -> &'static str {
        match self {
            HomeKey::Reflection => "reflections-takeover.json",
            HomeKey::Evolve => "evolve-home-move.json",
        }
    }

    /// What the branch of the MANIFEST change starts with.
    fn branch_prefix(self) -> &'static str {
        match self {
            HomeKey::Reflection => "crystalline/takeover",
            HomeKey::Evolve => "crystalline/evolve-home",
        }
    }

    /// What the record is the last one of.
    fn record_of(self) -> &'static str {
        match self {
            HomeKey::Reflection => "Reflection takeover",
            HomeKey::Evolve => "move of the evolve home",
        }
    }

    /// The title of the commit and of the pull request.
    fn title(self, domain: &str) -> String {
        match self {
            HomeKey::Reflection => format!("Move the Reflection of {domain} to this server"),
            HomeKey::Evolve => format!("Move the evolve home of {domain} to this server"),
        }
    }

    /// The text of the pull request that makes `home` the home.
    fn body(self, domain: &str, home: &str) -> String {
        match self {
            HomeKey::Reflection => format!(
                "This changes only the MANIFEST of the domain {domain}: {home} becomes the home of its Reflection. After the merge that server restores the Reflection from the branch `{BACKUP_BRANCH}`."
            ),
            HomeKey::Evolve => format!(
                "This changes only the MANIFEST of the domain {domain}: {home} becomes the home of its scheduled evolve runs. After the merge the old home refuses scheduled evolve runs of this domain."
            ),
        }
    }
}

/// Where a takeover stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case")]
pub enum Step {
    /// The MANIFEST commit is next. Nothing was sent to GitHub yet.
    ChangingHome,
    /// The MANIFEST commit was sent. Without an answer it may have landed.
    SendingHome,
    /// The connected branch names this server, and the pull is next. The
    /// change is never sent again.
    HomeLanded,
    /// The change waits in a pull request.
    WaitingMerge {
        /// The pull request's number.
        number: u64,
        /// Where a person opens it.
        url: String,
    },
    /// This server is the home, and its folder is being replaced.
    Restoring,
    /// The Reflection is here.
    Done,
    /// The pull request was closed without a merge, so nothing changed.
    Declined,
    /// The connected branch names another home than this server after all, so
    /// the takeover ended and nothing was replaced.
    Superseded {
        /// The home it names, if any.
        home: Option<String>,
        /// Our pull request, when it is still open because closing it failed.
        #[serde(default)]
        left_open: Option<u64>,
    },
    /// The backup waits for an admin, because its branch holds a commit this
    /// server did not write.
    BackupHeld {
        /// The commit [`BACKUP_BRANCH`] points at.
        head: String,
    },
}

/// The record of a takeover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Takeover {
    /// Schema version, [`TAKEOVER_VERSION`].
    pub v: u32,
    /// Where it stands.
    pub step: Step,
    /// The home before it, `None` when the domain had none.
    #[serde(default)]
    pub old_home: Option<String>,
    /// This server's address.
    pub new_home: String,
    /// The admin who started it.
    pub by: String,
    /// When it started, RFC 3339 in UTC.
    pub started_at: String,
    /// The branch of the MANIFEST change ([`takeover_branch`]).
    #[serde(default)]
    pub branch: Option<String>,
    /// The name of the folder the old Reflection was set aside in.
    #[serde(default)]
    pub set_aside: Option<String>,
    /// The backup commit the Reflection was restored from.
    #[serde(default)]
    pub commit: Option<String>,
    /// How many files were restored.
    #[serde(default)]
    pub files: usize,
    /// Which home moves. Left out for the Reflection's, so its record reads
    /// as it always did.
    #[serde(default, skip_serializing_if = "HomeKey::is_reflection")]
    pub key: HomeKey,
}

/// What [`change_home`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeChange {
    /// The change is a commit on the connected branch.
    Committed {
        /// That commit.
        sha: String,
    },
    /// The change waits in a pull request of its own.
    Proposed {
        /// The pull request's number.
        number: u64,
        /// Where a person opens it.
        url: String,
        /// The branch it comes from.
        branch: String,
    },
    /// The MANIFEST at the head of the connected branch says it already.
    AlreadyHome,
}

/// The record of the last takeover, see [`read_move`].
pub fn read(state_dir: &Path) -> Result<Option<Takeover>, RemoteError> {
    read_move(state_dir, HomeKey::Reflection)
}

/// The record of the last move of the home `key` names, for the domain whose
/// origin state lives in `state_dir`, or `None` when there is none. A file
/// that cannot be read is an error and not a missing record: a takeover may
/// have stopped half way. It stays as it is until the next takeover writes
/// over it. A newer build's record loads as long as its step is one this build
/// knows. The record's own key is always `key`, whatever the file says, so
/// [`save`] writes the file it came from.
pub fn read_move(state_dir: &Path, key: HomeKey) -> Result<Option<Takeover>, RemoteError> {
    let path = state_dir.join(key.state_file());
    let read: Result<Takeover, String> = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => Err(e.to_string()),
    };
    match read {
        Ok(record) => Ok(Some(Takeover { key, ..record })),
        Err(e) => Err(RemoteError::Refused(format!(
            "the record of the last {} cannot be read ({}: {e}); start it again to write a new one",
            key.record_of(),
            path.display()
        ))),
    }
}

/// [`read`] for a caller that goes on without a record it cannot read; the
/// log says so.
pub fn load(state_dir: &Path) -> Option<Takeover> {
    read(state_dir)
        .inspect_err(|e| tracing::warn!("{e}"))
        .ok()
        .flatten()
}

/// Whether there is a record, readable or not: a takeover ran here once, so
/// another server may still write to the backup branch. A move of the evolve
/// home does not touch that branch and does not count.
pub fn exists(state_dir: &Path) -> bool {
    std::fs::symlink_metadata(state_dir.join(HomeKey::Reflection.state_file())).is_ok()
}

/// Save the record in the file of its key, before the step it names begins.
pub fn save(state_dir: &Path, takeover: &Takeover) -> Result<(), RemoteError> {
    std::fs::create_dir_all(state_dir)?;
    let bytes =
        serde_json::to_vec_pretty(takeover).map_err(|e| RemoteError::State(e.to_string()))?;
    // Through a temp file and a rename, so a crash mid-write leaves the old
    // record or the new one, never half of one.
    let file = takeover.key.state_file();
    let tmp = state_dir.join(format!("{file}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, state_dir.join(file))?;
    Ok(())
}

/// Remove the record of the last takeover. No record is fine.
pub fn remove(state_dir: &Path) -> Result<(), RemoteError> {
    remove_move(state_dir, HomeKey::Reflection)
}

/// Remove the record of the last move of the home `key` names. No record is
/// fine.
pub fn remove_move(state_dir: &Path, key: HomeKey) -> Result<(), RemoteError> {
    match std::fs::remove_file(state_dir.join(key.state_file())) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// A fresh name for the branch of `domain`'s MANIFEST change:
/// `crystalline/takeover-<slug>-<hex8>` or
/// `crystalline/evolve-home-<slug>-<hex8>`, the slug a share branch has. Save
/// it in the record before [`change_home`] gets it.
pub fn takeover_branch(key: HomeKey, domain: &str) -> String {
    let slug = crate::ops::branch_slug(domain);
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    format!("{}-{slug}-{suffix}", key.branch_prefix())
}

/// The branches of our own that are still on GitHub.
const BRANCHES_FILE: &str = "reflections-takeover-branches.json";

/// One branch a takeover made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OwnBranch {
    branch: String,
    /// The commit it held then. A branch at another one has somebody else's
    /// work on it.
    commit: String,
}

fn own_branches(state_dir: &Path) -> Vec<OwnBranch> {
    std::fs::read(state_dir.join(BRANCHES_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_own_branches(state_dir: &Path, branches: &[OwnBranch]) -> Result<(), RemoteError> {
    let path = state_dir.join(BRANCHES_FILE);
    if branches.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    std::fs::create_dir_all(state_dir)?;
    let bytes =
        serde_json::to_vec_pretty(branches).map_err(|e| RemoteError::State(e.to_string()))?;
    let tmp = state_dir.join(format!("{BRANCHES_FILE}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Remember `branch`, which [`change_home`] made, with the commit it holds,
/// so [`retire_branches`] deletes it later. Answers whether it is remembered:
/// a branch that is not there is not.
pub async fn note_branch(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state_dir: &Path,
    branch: &str,
) -> Result<bool, RemoteError> {
    let mut branches = own_branches(state_dir);
    if branches.iter().any(|own| own.branch == branch) {
        return Ok(true);
    }
    let Some(commit) = provider.branch_ref(spec, branch).await? else {
        return Ok(false);
    };
    branches.push(OwnBranch {
        branch: branch.to_string(),
        commit,
    });
    save_own_branches(state_dir, &branches)?;
    Ok(true)
}

/// Whether [`retire_branches`] has something left to do. Asks no network.
pub fn has_branches(state_dir: &Path) -> bool {
    state_dir.join(BRANCHES_FILE).exists()
}

/// Delete the branches of our takeovers, and answer whether none is left. One
/// an open pull request comes from or goes to waits. One that holds another
/// commit than ours stays for good, and so does one GitHub does not let us
/// delete. Another failure is an error, and the next call tries again.
pub async fn retire_branches(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state_dir: &Path,
) -> Result<bool, RemoteError> {
    let mut branches = own_branches(state_dir);
    if branches.is_empty() {
        save_own_branches(state_dir, &[])?;
        return Ok(true);
    }
    let open = provider.list_open_proposals(spec).await?;
    let mut waiting = Vec::new();
    while let Some(own) = branches.pop() {
        if open
            .iter()
            .any(|pr| pr.branch == own.branch || pr.base == own.branch)
        {
            waiting.push(own);
            continue;
        }
        if provider.branch_ref(spec, &own.branch).await?.as_ref() == Some(&own.commit) {
            match provider.delete_branch(spec, &own.branch).await {
                Ok(()) => {}
                Err(
                    e @ (RemoteError::BranchProtected { .. }
                    | RemoteError::Refused(_)
                    | RemoteError::Api {
                        status: 400..=499, ..
                    }),
                ) => tracing::warn!(
                    "the branch {} of a home change stays on GitHub: {e}",
                    own.branch
                ),
                Err(e) => return Err(e),
            }
        }
        let left: Vec<OwnBranch> = waiting.iter().chain(&branches).cloned().collect();
        save_own_branches(state_dir, &left)?;
    }
    Ok(waiting.is_empty())
}

/// The MANIFEST of the domain on the connected branch.
struct Manifest {
    head: String,
    path: String,
    text: String,
}

/// The text of the domain's MANIFEST at the head of the connected branch.
pub async fn manifest_text(
    provider: &dyn Provider,
    spec: &OriginSpec,
) -> Result<String, RemoteError> {
    Ok(manifest_at_head(provider, spec).await?.text)
}

async fn manifest_at_head(
    provider: &dyn Provider,
    spec: &OriginSpec,
) -> Result<Manifest, RemoteError> {
    let subpath = spec
        .subpath
        .as_deref()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty());
    let path = match subpath {
        Some(sub) => format!("{sub}/MANIFEST.md"),
        None => "MANIFEST.md".to_string(),
    };
    let head = match provider.branch_head(spec, None).await? {
        HeadProbe::Changed { head, .. } => head,
        HeadProbe::Unchanged => {
            return Err(RemoteError::api(
                0,
                "the origin reported no branch head for an unconditional probe",
            ));
        }
    };
    let bytes = provider
        .read_file(spec, &head, &path)
        .await?
        .ok_or_else(|| RemoteError::NotADomain {
            repo: spec.repo.clone(),
            path: subpath.map(str::to_string),
            candidates: Vec::new(),
            more_candidates: 0,
        })?;
    let text = String::from_utf8(bytes).map_err(|_| {
        RemoteError::Refused(format!(
            "{path} on the branch {} is not UTF-8 text; correct it there, then try again",
            spec.branch
        ))
    })?;
    Ok(Manifest { head, path, text })
}

/// Change the MANIFEST at the head of the connected branch with `edit`, in a
/// commit that holds this one file. With `direct` the commit goes onto the
/// connected branch, with one retry on the new head when the branch moved
/// underneath. Without it, or when the branch refuses direct commits, it goes
/// on `branch` with a pull request of its own. `key` decides what the commit
/// and the pull request say, and `edit` what changes.
///
/// The MANIFEST is read from the forge and never from the local copy, which
/// may hold edits nobody shared. Calling this again with the same `branch`
/// after a lost answer or a restart changes nothing twice: a change that
/// landed reads as [`HomeChange::AlreadyHome`], a pull request still open
/// from `branch` is returned as it is, and a branch without one gets one.
pub async fn change_home(
    provider: &dyn Provider,
    spec: &OriginSpec,
    key: HomeKey,
    domain: &str,
    branch: &str,
    direct: bool,
    edit: &(dyn Fn(&str) -> Result<String, RemoteError> + Sync),
) -> Result<HomeChange, RemoteError> {
    let title = key.title(domain);
    let mut retried = false;
    loop {
        let Manifest { head, path, text } = manifest_at_head(provider, spec).await?;
        let changed = edit(&text)?;
        if changed == text {
            return Ok(HomeChange::AlreadyHome);
        }
        // The branch is there only when an earlier call made it, so the
        // connected branch is not tried again. Asked after the MANIFEST: a
        // merge can leave the branch behind.
        if provider.branch_ref(spec, branch).await?.is_some() {
            return match open_proposal(provider, spec, branch).await? {
                Some(open) => Ok(open),
                None => propose(provider, spec, key, domain, branch, &changed).await,
            };
        }
        let write = TreeWrite {
            path: path.clone(),
            write: crate::ops::tree_content(provider, spec, changed.as_bytes()).await?,
        };
        let tree = provider.create_tree(spec, &head, &[write]).await?;
        let commit = provider
            .create_commit(spec, &title, &tree, std::slice::from_ref(&head))
            .await?;
        if direct {
            match provider
                .update_branch(spec, &spec.branch, &commit, false)
                .await
            {
                Ok(()) => return Ok(HomeChange::Committed { sha: commit }),
                Err(RemoteError::NotFastForward { .. }) if !retried => {
                    retried = true;
                    continue;
                }
                // The same commit goes out as a pull request below.
                Err(RemoteError::BranchProtected { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        provider.create_branch(spec, branch, &commit).await?;
        return propose(provider, spec, key, domain, branch, &changed).await;
    }
}

/// The open pull request from this repository's `branch` into the connected
/// branch, if there is one. A fork's branch of the same name is not ours.
///
/// Without the branch there is none, and the pull requests are not listed: a
/// credential that commits onto the connected branch may lack the right to
/// read them.
pub async fn open_proposal(
    provider: &dyn Provider,
    spec: &OriginSpec,
    branch: &str,
) -> Result<Option<HomeChange>, RemoteError> {
    if provider.branch_ref(spec, branch).await?.is_none() {
        return Ok(None);
    }
    let open = provider.list_open_proposals(spec).await?;
    Ok(open
        .into_iter()
        .find(|pr| {
            pr.branch == branch
                && pr.base == spec.branch
                && pr
                    .head_repo
                    .as_deref()
                    .is_some_and(|repo| repo.eq_ignore_ascii_case(&spec.repo))
        })
        .map(|pr| HomeChange::Proposed {
            number: pr.number,
            url: pr.url,
            branch: pr.branch,
        }))
}

/// Open the pull request for the commit `branch` holds, which makes the
/// MANIFEST read `changed`.
async fn propose(
    provider: &dyn Provider,
    spec: &OriginSpec,
    key: HomeKey,
    domain: &str,
    branch: &str,
    changed: &str,
) -> Result<HomeChange, RemoteError> {
    let home = match key.home_of(changed) {
        Some(home) => format!("the server {home}"),
        None => "another server".to_string(),
    };
    let handle = provider
        .create_proposal(
            spec,
            &ProposalRequest {
                title: key.title(domain),
                body: key.body(domain, &home),
                branch: branch.to_string(),
                base_branch: spec.branch.clone(),
            },
        )
        .await?;
    Ok(HomeChange::Proposed {
        number: handle.number,
        url: handle.url,
        branch: branch.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(step: Step) -> Takeover {
        Takeover {
            v: TAKEOVER_VERSION,
            step,
            old_home: Some("https://old.example.com".to_string()),
            new_home: "https://new.example.com".to_string(),
            by: "ada".to_string(),
            started_at: "2026-12-21T14:02:00Z".to_string(),
            branch: Some("crystalline/takeover-eng-0a1b2c3d".to_string()),
            set_aside: Some("20261221T140200Z".to_string()),
            commit: Some("abc".to_string()),
            files: 48,
            key: HomeKey::Reflection,
        }
    }

    #[test]
    fn the_record_survives_a_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        assert_eq!(load(&dir), None, "no record yet");
        for step in [
            Step::ChangingHome,
            Step::WaitingMerge {
                number: 7,
                url: "https://github.test/pulls/7".to_string(),
            },
            Step::Restoring,
            Step::Done,
            Step::Declined,
            Step::BackupHeld {
                head: "def".to_string(),
            },
        ] {
            let written = record(step);
            save(&dir, &written).unwrap();
            assert_eq!(load(&dir), Some(written));
        }
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["reflections-takeover.json"], "no temp file stays");
        remove(&dir).unwrap();
        assert_eq!(load(&dir), None);
        remove(&dir).unwrap();
    }

    #[test]
    fn the_two_records_live_side_by_side() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let reflection = record(Step::BackupHeld {
            head: "def".to_string(),
        });
        let evolve = Takeover {
            key: HomeKey::Evolve,
            ..record(Step::ChangingHome)
        };
        save(dir, &reflection).unwrap();
        save(dir, &evolve).unwrap();
        assert_eq!(read(dir).unwrap(), Some(reflection.clone()));
        assert_eq!(read_move(dir, HomeKey::Evolve).unwrap(), Some(evolve));

        let json = |file: &str| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(dir.join(file)).unwrap()).unwrap()
        };
        assert_eq!(json("reflections-takeover.json").get("key"), None);
        assert_eq!(json("evolve-home-move.json")["key"], "evolve");

        remove_move(dir, HomeKey::Evolve).unwrap();
        assert_eq!(read_move(dir, HomeKey::Evolve).unwrap(), None);
        assert_eq!(read(dir).unwrap(), Some(reflection));
    }

    /// The file a record was read from is the one it is saved to.
    #[test]
    fn a_wrong_key_in_a_file_does_not_count() {
        let tmp = tempfile::tempdir().unwrap();
        save(tmp.path(), &record(Step::ChangingHome)).unwrap();
        std::fs::rename(
            tmp.path().join("reflections-takeover.json"),
            tmp.path().join("evolve-home-move.json"),
        )
        .unwrap();
        let read = read_move(tmp.path(), HomeKey::Evolve).unwrap().unwrap();
        assert_eq!(read.key, HomeKey::Evolve);
    }

    #[test]
    fn an_unreadable_evolve_record_names_the_move() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("evolve-home-move.json");
        std::fs::write(&path, "{ half").unwrap();
        let error = read_move(tmp.path(), HomeKey::Evolve)
            .unwrap_err()
            .to_string();
        let start = format!(
            "the record of the last move of the evolve home cannot be read ({}: ",
            path.display()
        );
        assert!(error.contains(&start), "{error}");
        assert!(
            error.ends_with("); start it again to write a new one"),
            "{error}"
        );
        assert!(!exists(tmp.path()), "it says nothing about a takeover");
    }

    #[test]
    fn a_record_with_only_the_required_fields_loads() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("reflections-takeover.json"),
            r#"{"v":1,"step":{"name":"restoring"},"new_home":"https://new.example.com","by":"ada","started_at":"2026-12-21T14:02:00Z"}"#,
        )
        .unwrap();
        let loaded = load(tmp.path()).unwrap();
        assert_eq!(loaded.step, Step::Restoring);
        assert_eq!((loaded.old_home, loaded.branch), (None, None));
        assert_eq!(loaded.files, 0);
    }

    #[test]
    fn a_newer_record_loads_when_its_step_is_known_and_else_reads_as_none() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("reflections-takeover.json");
        let newer = |step: &str| {
            format!(
                r#"{{"v":2,"step":{{"name":"{step}"}},"new_home":"https://new.example.com","by":"ada","started_at":"2026-12-21T14:02:00Z","later":true}}"#
            )
        };
        std::fs::write(&path, newer("done")).unwrap();
        assert_eq!(load(tmp.path()).unwrap().step, Step::Done);
        for unreadable in [newer("a_later_step"), "{ half".to_string()] {
            std::fs::write(&path, &unreadable).unwrap();
            assert_eq!(load(tmp.path()), None);
            assert!(read(tmp.path()).is_err(), "it is no missing record");
            assert!(exists(tmp.path()));
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                unreadable,
                "reading never changes the file"
            );
        }
    }

    #[test]
    fn the_branch_name_holds_the_domain_and_eight_hex_digits() {
        let name = takeover_branch(HomeKey::Reflection, "Team Café/Ops");
        let suffix = name
            .strip_prefix("crystalline/takeover-team-caf--ops-")
            .unwrap_or_else(|| panic!("{name}"));
        assert_eq!(suffix.len(), 8);
        assert!(
            suffix
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "{suffix}"
        );
        assert_ne!(name, takeover_branch(HomeKey::Reflection, "Team Café/Ops"));
    }

    #[test]
    fn the_evolve_branch_has_a_name_of_its_own() {
        let name = takeover_branch(HomeKey::Evolve, "Team Café/Ops");
        let suffix = name
            .strip_prefix("crystalline/evolve-home-team-caf--ops-")
            .unwrap_or_else(|| panic!("{name}"));
        assert_eq!(suffix.len(), 8);
        assert!(
            suffix
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "{suffix}"
        );
    }
}

//! Making this server the Reflection home of a connected domain: the durable
//! record of a takeover ([`Takeover`]) and the one commit that names the new
//! home in the domain's MANIFEST ([`change_home`]).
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

/// The record of the domain's last takeover.
const STATE_FILE: &str = "reflections-takeover.json";

/// The schema version this build writes ([`Takeover::v`]).
pub const TAKEOVER_VERSION: u32 = 1;

/// Where a takeover stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "snake_case")]
pub enum Step {
    /// The MANIFEST commit is on its way.
    ChangingHome,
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

/// The record of the domain whose origin state lives in `state_dir`, or
/// `None` when there is none. One that cannot be read counts as none, as with
/// the backup state beside it, and the log says so: the domain works on, and
/// the file stays as it is until the next takeover writes over it. A newer
/// build's record loads as long as its step is one this build knows.
pub fn load(state_dir: &Path) -> Option<Takeover> {
    let path = state_dir.join(STATE_FILE);
    let read = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => Err(e.to_string()),
    };
    read.inspect_err(|e| {
        tracing::warn!(
            "the record of a Reflection takeover at {} cannot be read and counts as none: {e}",
            path.display()
        );
    })
    .ok()
}

/// Save the record, before the step it names begins.
pub fn save(state_dir: &Path, takeover: &Takeover) -> Result<(), RemoteError> {
    std::fs::create_dir_all(state_dir)?;
    let bytes =
        serde_json::to_vec_pretty(takeover).map_err(|e| RemoteError::State(e.to_string()))?;
    // Through a temp file and a rename, so a crash mid-write leaves the old
    // record or the new one, never half of one.
    let tmp = state_dir.join(format!("{STATE_FILE}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, state_dir.join(STATE_FILE))?;
    Ok(())
}

/// Remove the record. No record is fine.
pub fn remove(state_dir: &Path) -> Result<(), RemoteError> {
    match std::fs::remove_file(state_dir.join(STATE_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// A fresh name for the branch of `domain`'s MANIFEST change:
/// `crystalline/takeover-<slug>-<hex8>`, the slug a share branch has. Save it
/// in the record before [`change_home`] gets it.
pub fn takeover_branch(domain: &str) -> String {
    let slug = crate::ops::branch_slug(domain);
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    format!("crystalline/takeover-{slug}-{suffix}")
}

/// Change the MANIFEST at the head of the connected branch with `edit`, in a
/// commit that holds this one file. With `direct` the commit goes onto the
/// connected branch, with one retry on the new head when the branch moved
/// underneath. Without it, or when the branch refuses direct commits, it goes
/// on `branch` with a pull request of its own.
///
/// The MANIFEST is read from the forge and never from the local copy, which
/// may hold edits nobody shared. Calling this again with the same `branch`
/// after a lost answer or a restart changes nothing twice: a change that
/// landed reads as [`HomeChange::AlreadyHome`], a pull request still open
/// from `branch` is returned as it is, and a branch without one gets one.
pub async fn change_home(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain: &str,
    branch: &str,
    direct: bool,
    edit: &(dyn Fn(&str) -> Result<String, RemoteError> + Sync),
) -> Result<HomeChange, RemoteError> {
    let subpath = spec
        .subpath
        .as_deref()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty());
    let path = match subpath {
        Some(sub) => format!("{sub}/MANIFEST.md"),
        None => "MANIFEST.md".to_string(),
    };
    let title = format!("Move the Reflection of {domain} to this server");
    let mut retried = false;
    loop {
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
                None => propose(provider, spec, domain, branch, title).await,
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
        return propose(provider, spec, domain, branch, title).await;
    }
}

/// The open pull request from this repository's `branch` into the connected
/// branch, if there is one. A fork's branch of the same name is not ours.
async fn open_proposal(
    provider: &dyn Provider,
    spec: &OriginSpec,
    branch: &str,
) -> Result<Option<HomeChange>, RemoteError> {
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

/// Open the pull request for the commit `branch` holds.
async fn propose(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain: &str,
    branch: &str,
    title: String,
) -> Result<HomeChange, RemoteError> {
    let body = format!(
        "This changes only the MANIFEST of the domain {domain}: another server becomes the home of its Reflection. After the merge that server restores the Reflection from the branch `{BACKUP_BRANCH}`."
    );
    let handle = provider
        .create_proposal(
            spec,
            &ProposalRequest {
                title,
                body,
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
        assert_eq!(names, [STATE_FILE], "no temp file stays");
        remove(&dir).unwrap();
        assert_eq!(load(&dir), None);
        remove(&dir).unwrap();
    }

    #[test]
    fn a_record_with_only_the_required_fields_loads() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(STATE_FILE),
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
        let path = tmp.path().join(STATE_FILE);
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
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                unreadable,
                "reading never changes the file"
            );
        }
    }

    #[test]
    fn the_branch_name_holds_the_domain_and_eight_hex_digits() {
        let name = takeover_branch("Team Café/Ops");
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
        assert_ne!(name, takeover_branch("Team Café/Ops"));
    }
}

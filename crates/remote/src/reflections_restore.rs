//! Bringing a home instance's Reflection back from its backup branch
//! ([`BACKUP_BRANCH`]): a rebuilt or moved home that adds the domain again,
//! or becomes its home later, finds its `reflections/` folder empty and
//! takes what the branch holds.
//!
//! The steps, in order: [`begin`] writes a marker beside the backup state
//! before any file is written; [`fetch_and_write`] downloads the branch and
//! writes every file the folder lacks; the caller indexes the folder; then
//! [`finish`] saves the backup state, records the outcome and removes the
//! marker. A crash anywhere in between leaves the marker, and the next
//! attempt writes what is still missing. A folder that already holds a
//! backed-up file is never written to ([`finish_skipped`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::RemoteError;
use crate::provider::{OriginSpec, Provider};
use crate::reflections_backup::{self, BACKUP_BRANCH, BackupState};

/// The marker of a restore that has started and not finished.
const MARKER_FILE: &str = "reflections-restore.pending";

/// The record of a finished restore.
const DONE_FILE: &str = "reflections-restore.json";

/// A file the branch holds that was too large to restore, with its size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedLarge {
    /// The path inside the Reflection folder.
    pub path: String,
    /// Its size in bytes.
    pub bytes: u64,
}

/// How a restore ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// The branch's files were written into the folder.
    Restored {
        /// The commit of [`BACKUP_BRANCH`] they came from.
        commit: String,
        /// How many files the folder holds from it now.
        files: usize,
        /// The files too large to restore.
        skipped_large: Vec<SkippedLarge>,
    },
    /// There is no backup branch, or it holds nothing of this domain.
    NothingToRestore {
        /// The branch's commit, when there is a branch.
        commit: Option<String>,
    },
    /// The folder already held a backed-up file, so nothing was written.
    SkippedNotEmpty,
}

impl RestoreOutcome {
    /// The wire word (`reflection_restore.state`).
    pub fn word(&self) -> &'static str {
        match self {
            RestoreOutcome::Restored { .. } => "restored",
            RestoreOutcome::NothingToRestore { .. } => "nothing_to_restore",
            RestoreOutcome::SkippedNotEmpty => "skipped_not_empty",
        }
    }
}

/// What [`fetch_and_write`] found and wrote, for [`finish`].
#[derive(Debug, Clone)]
pub struct Fetched {
    /// The head of [`BACKUP_BRANCH`], `None` when there is no branch.
    commit: Option<String>,
    /// Repo path to the bytes the branch holds for this domain's Reflection.
    branch: BTreeMap<String, Vec<u8>>,
    /// The files too large to restore.
    skipped_large: Vec<SkippedLarge>,
}

/// What the record of a finished restore holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DoneRecord {
    v: u32,
    state: String,
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    files: usize,
    #[serde(default)]
    skipped_large: Vec<SkippedLarge>,
    finished_at: String,
}

/// Whether a restore has started for the domain whose origin state lives in
/// `state_dir` and not finished: its marker is there.
pub fn is_pending(state_dir: &Path) -> bool {
    state_dir.join(MARKER_FILE).exists()
}

/// Whether the question is settled for good: a restore finished (restored,
/// nothing to restore, or skipped), or this instance has backed the
/// Reflection up already, which makes it the branch's writer.
pub fn is_finished(state_dir: &Path) -> bool {
    state_dir.join(DONE_FILE).exists() || reflections_backup::load(state_dir).head.is_some()
}

/// Write the marker: from now on the Reflection waits for the restore. Done
/// before any file of the restore is written.
pub fn begin(state_dir: &Path) -> Result<(), RemoteError> {
    std::fs::create_dir_all(state_dir)?;
    let text = format!(
        "{{\"v\":1,\"started_at\":\"{}\"}}\n",
        crystalline_core::time::now().rfc3339_secs_z()
    );
    write_atomic(&state_dir.join(MARKER_FILE), text.as_bytes())?;
    Ok(())
}

/// Take back the marker of a restore that is not to run here after all,
/// before any file was written: the gate opens again.
pub fn take_back(state_dir: &Path) -> Result<(), RemoteError> {
    match std::fs::remove_file(state_dir.join(MARKER_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Whether the Reflection folder of the domain at `root` holds a file a
/// backup would carry (pages, the pact, threads, the Reflection's files),
/// other than a file `ignore` accepts (the path below the folder and its
/// bytes). Asked when a restore is decided, never on a gate.
pub fn holds_backed_up_file(
    root: &Path,
    ignore: &dyn Fn(&str, &[u8]) -> bool,
) -> Result<bool, RemoteError> {
    let files = reflections_backup::collect(root, None)?;
    Ok(files.iter().any(|(rel, bytes)| {
        let inner = rel.split_once('/').map(|(_, inner)| inner).unwrap_or("");
        !ignore(inner, bytes)
    }))
}

/// Download [`BACKUP_BRANCH`] and write every file of this domain's
/// Reflection it holds that the folder at `domain_root` lacks. A file that
/// is there already is kept, unless `replaceable` accepts it (the path below
/// the folder and the bytes on disk): the starter pact a switch wrote. Each
/// file is written through a temp file and a rename, so a crash leaves a
/// whole file or none. The marker ([`begin`]) must be on disk first.
pub async fn fetch_and_write(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    replaceable: &(dyn Fn(&str, &[u8]) -> bool + Sync),
) -> Result<Fetched, RemoteError> {
    if !is_pending(state_dir) {
        return Err(RemoteError::State(
            "a Reflection restore was started without its marker".to_string(),
        ));
    }
    // A temp file an earlier attempt left when it stopped between the
    // write and the rename goes first.
    if let Some(folder) = disk_folder(domain_root) {
        remove_stale_temps(&domain_root.join(folder));
    }
    let Some(commit) = provider.branch_ref(spec, BACKUP_BRANCH).await? else {
        return Ok(Fetched {
            commit: None,
            branch: BTreeMap::new(),
            skipped_large: Vec::new(),
        });
    };
    let bytes = provider.tarball(spec, &commit).await?;
    let (extracted, large) = crate::archive::extract_tarball(&bytes, spec.subpath.as_deref())?;
    let prefix = spec
        .subpath
        .as_deref()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty());
    let repo_path = |rel: &str| match prefix {
        Some(sub) => format!("{sub}/{rel}"),
        None => rel.to_string(),
    };
    let mut branch = BTreeMap::new();
    for (rel, content) in extracted {
        if reflections_backup::backs_up(&rel) {
            branch.insert(repo_path(&rel), content);
        }
    }
    let skipped_large: Vec<SkippedLarge> = large
        .into_iter()
        .filter(|(rel, _)| reflections_backup::backs_up(rel))
        .filter_map(|(rel, bytes)| {
            let inner = rel.split_once('/')?.1.to_string();
            Some(SkippedLarge { path: inner, bytes })
        })
        .collect();
    // The folder as the domain spells it on disk; with none there, as the
    // backup spells it, so the next backup reads the same paths.
    let disk_folder = disk_folder(domain_root);
    for (repo, content) in &branch {
        let Some(inner) = reflections_backup::reflection_path(spec, repo) else {
            continue;
        };
        let folder = match &disk_folder {
            Some(name) => name.clone(),
            None => repo_folder(spec, repo),
        };
        let target = join_inner(&domain_root.join(&folder), inner);
        match std::fs::read(&target) {
            Ok(there) if !replaceable(inner, &there) => continue,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(RemoteError::working_tree(format!("{folder}/{inner}"), e)),
        }
        write_atomic(&target, content)
            .map_err(|e| RemoteError::working_tree(format!("{folder}/{inner}"), e))?;
        // A page gets its baseline the way a page that lost it is read: the
        // sections whose text is still as last reflected
        // (`crystalline_core::reflection::seed_baseline`), so a section a
        // person changed after the last reflect stays a person's change.
        if let crystalline_core::reflection::ReflectionFile::Page(_) =
            crystalline_core::reflection::classify(inner)
            && let Ok(text) = std::str::from_utf8(content)
        {
            let baseline = crystalline_core::reflection::seed_baseline(text);
            let at = join_inner(
                &domain_root.join(&folder),
                &crystalline_core::reflection::baseline_path(inner),
            );
            if !baseline.is_empty() && !at.exists() {
                write_atomic(&at, baseline.as_bytes()).map_err(|e| {
                    RemoteError::working_tree(format!("{folder}/{inner} (its baseline)"), e)
                })?;
            }
        }
    }
    Ok(Fetched {
        commit: Some(commit),
        branch,
        skipped_large,
    })
}

/// End a restore after [`fetch_and_write`] and the caller's index pass:
/// save the backup state (the branch's head, and for every file the folder
/// holds the hash of the branch's copy, so the next backup commits only
/// what differs from the branch), record the outcome and remove the marker.
/// A file the branch holds that the folder does not (one too large to
/// restore) is left out of the state, so the next backup never deletes it.
pub fn finish(
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    fetched: Fetched,
) -> Result<RestoreOutcome, RemoteError> {
    let outcome = match &fetched.commit {
        Some(commit) if !fetched.branch.is_empty() => {
            let on_disk = reflections_backup::collect_backup(spec, domain_root)?;
            let mut files = BTreeMap::new();
            for path in on_disk.keys() {
                if let Some(bytes) = fetched.branch.get(path) {
                    files.insert(path.clone(), crate::state::sha256_hex(bytes));
                }
            }
            let restored = files.len();
            reflections_backup::save(
                state_dir,
                &BackupState {
                    v: 1,
                    head: Some(commit.clone()),
                    files,
                },
            )?;
            RestoreOutcome::Restored {
                commit: commit.clone(),
                files: restored,
                skipped_large: fetched.skipped_large.clone(),
            }
        }
        commit => RestoreOutcome::NothingToRestore {
            commit: commit.clone(),
        },
    };
    record(state_dir, &outcome)?;
    Ok(outcome)
}

/// End the question for a folder that already holds backed-up files:
/// nothing is written, and the outcome is recorded.
pub fn finish_skipped(state_dir: &Path) -> Result<RestoreOutcome, RemoteError> {
    let outcome = RestoreOutcome::SkippedNotEmpty;
    record(state_dir, &outcome)?;
    Ok(outcome)
}

/// Write the record of a finished restore, then remove the marker.
fn record(state_dir: &Path, outcome: &RestoreOutcome) -> Result<(), RemoteError> {
    let (commit, files, skipped_large) = match outcome {
        RestoreOutcome::Restored {
            commit,
            files,
            skipped_large,
        } => (Some(commit.clone()), *files, skipped_large.clone()),
        RestoreOutcome::NothingToRestore { commit } => (commit.clone(), 0, Vec::new()),
        RestoreOutcome::SkippedNotEmpty => (None, 0, Vec::new()),
    };
    let done = DoneRecord {
        v: 1,
        state: outcome.word().to_string(),
        commit,
        files,
        skipped_large,
        finished_at: crystalline_core::time::now().rfc3339_secs_z(),
    };
    std::fs::create_dir_all(state_dir)?;
    let bytes = serde_json::to_vec_pretty(&done).map_err(|e| RemoteError::State(e.to_string()))?;
    write_atomic(&state_dir.join(DONE_FILE), &bytes)?;
    match std::fs::remove_file(state_dir.join(MARKER_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Remove every temp file a stopped restore left under `folder`
/// (`.NAME.restore.tmp`). Best effort: a file that cannot be removed stays,
/// and the next write of the same name replaces it.
fn remove_stale_temps(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            remove_stale_temps(&path);
        } else if kind.is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with('.') && n.ends_with(TEMP_SUFFIX))
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The end of a restore's temp file name.
const TEMP_SUFFIX: &str = ".restore.tmp";

/// The Reflection's folder at `root` as it is spelled on disk, if there is one.
fn disk_folder(root: &Path) -> Option<String> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| n.eq_ignore_ascii_case(crystalline_core::reflection::REFLECTIONS_DIR))
        .collect();
    names.sort();
    names.into_iter().next()
}

/// The Reflection folder's name as the repo path `repo` spells it.
fn repo_folder(spec: &OriginSpec, repo: &str) -> String {
    let rest = match spec
        .subpath
        .as_deref()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty())
    {
        Some(sub) => repo
            .strip_prefix(sub)
            .and_then(|r| r.strip_prefix('/'))
            .unwrap_or(repo),
        None => repo,
    };
    rest.split('/')
        .next()
        .unwrap_or(crystalline_core::reflection::REFLECTIONS_DIR)
        .to_string()
}

/// `folder` joined with the slash path `inner`, one segment at a time.
fn join_inner(folder: &Path, inner: &str) -> PathBuf {
    inner
        .split('/')
        .fold(folder.to_path_buf(), |path, segment| path.join(segment))
}

/// Write `bytes` to `path` through a hidden temp file beside it and a
/// rename, so a reader sees the old file or the new one, never half of one.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("a file to restore has no folder"))?;
    std::fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("restore");
    let tmp = parent.join(format!(".{name}{TEMP_SUFFIX}"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_temp_file_is_removed_and_other_files_stay() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("reflections");
        std::fs::create_dir_all(folder.join("deep")).unwrap();
        std::fs::write(folder.join(".page.md.restore.tmp"), "half").unwrap();
        std::fs::write(folder.join("deep/.other.md.restore.tmp"), "half").unwrap();
        std::fs::write(folder.join("page.md"), "kept").unwrap();
        std::fs::write(folder.join(".hidden"), "kept").unwrap();
        remove_stale_temps(&folder);
        assert!(!folder.join(".page.md.restore.tmp").exists());
        assert!(!folder.join("deep/.other.md.restore.tmp").exists());
        assert!(folder.join("page.md").exists());
        assert!(folder.join(".hidden").exists());
    }

    #[test]
    fn a_folder_with_only_an_ignored_file_holds_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(!holds_backed_up_file(root, &|_, _| false).unwrap());
        std::fs::create_dir_all(root.join("reflections/.reflected")).unwrap();
        std::fs::write(root.join("reflections/.reflected/a.md"), "x").unwrap();
        std::fs::write(root.join("reflections/.a.md.tmp"), "x").unwrap();
        assert!(
            !holds_backed_up_file(root, &|_, _| false).unwrap(),
            "a baseline and a temp file are no backed-up file"
        );
        std::fs::write(root.join("reflections/PACT.md"), "starter").unwrap();
        assert!(holds_backed_up_file(root, &|_, _| false).unwrap());
        assert!(
            !holds_backed_up_file(root, &|inner, bytes| inner == "PACT.md"
                && bytes == b"starter")
            .unwrap()
        );
    }

    #[test]
    fn the_marker_and_the_record_say_where_a_restore_stands() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        assert!(!is_pending(&dir) && !is_finished(&dir));
        begin(&dir).unwrap();
        assert!(is_pending(&dir) && !is_finished(&dir));
        assert_eq!(
            finish_skipped(&dir).unwrap(),
            RestoreOutcome::SkippedNotEmpty
        );
        assert!(!is_pending(&dir) && is_finished(&dir));
    }

    #[test]
    fn a_backup_this_instance_made_settles_the_question() {
        let tmp = tempfile::tempdir().unwrap();
        reflections_backup::save(
            tmp.path(),
            &BackupState {
                v: 1,
                head: Some("abc".into()),
                files: BTreeMap::new(),
            },
        )
        .unwrap();
        assert!(is_finished(tmp.path()));
    }

    #[test]
    fn the_folder_is_taken_from_the_repo_path() {
        let spec = OriginSpec {
            repo: "acme/kb".into(),
            subpath: Some("kb/eng".into()),
            branch: "main".into(),
        };
        assert_eq!(repo_folder(&spec, "kb/eng/Reflections/a.md"), "Reflections");
        let root = OriginSpec {
            subpath: None,
            ..spec
        };
        assert_eq!(repo_folder(&root, "reflections/x/a.md"), "reflections");
    }
}

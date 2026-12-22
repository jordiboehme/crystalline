//! The backup of a home instance's Reflection: the whole `reflections/`
//! folder, committed to its own branch of the domain's repository. Single
//! writer (the home instance), so there is no merge; the branch shares no
//! history with the tracked one, so it never carries an engram.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::error::RemoteError;
use crate::provider::{CompareResult, OriginSpec, Provider, TreeContent, TreeWrite};

/// The branch a Reflection is backed up to. It shares the `crystalline/`
/// prefix with the share branches, so a cleanup that ever deletes branches
/// by prefix must name this one as an exception.
pub const BACKUP_BRANCH: &str = "crystalline/reflections";

const STATE_FILE: &str = "reflections-backup.json";

/// The files on the branch that were too large to restore here, by their
/// path below the Reflection folder. A file of its own, because the state is
/// started anew when it is lost.
const LARGE_FILE: &str = "reflections-too-large.json";

/// What the last backup committed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BackupState {
    /// Schema version, 1.
    pub v: u32,
    /// The commit the branch pointed at after the last backup.
    pub head: Option<String>,
    /// Repo path to SHA-256 of what that commit holds.
    pub files: BTreeMap<String, String>,
    /// The commit a backup was about to move the branch to. Still set when
    /// the backup stopped before it could record the move, so the next one
    /// knows that commit as its own.
    #[serde(default)]
    pub pending_head: Option<String>,
}

/// What one backup did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupOutcome {
    /// The folder matches the last backup.
    NothingToBackUp,
    /// A commit landed on the branch.
    Committed {
        /// The new head of [`BACKUP_BRANCH`].
        sha: String,
        /// How many paths the commit wrote or removed.
        files: usize,
    },
    /// Another server changed this domain's files on the branch, and the
    /// caller asked for a guard: nothing was written.
    HeadMoved {
        /// The commit [`BACKUP_BRANCH`] points at.
        head: String,
    },
}

/// The Reflection's folders at `root`: every top-level directory whose name
/// folds to `reflections`, in their spelling on disk, sorted. The layout
/// folds the case too, so a folder spelled `Reflections` is backed up on a
/// file system that keeps the case.
fn reflection_folders(root: &Path) -> Result<Vec<PathBuf>, RemoteError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(RemoteError::working_tree(".", e)),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| RemoteError::working_tree(".", e))?;
        let name = entry.file_name();
        let folds = name
            .to_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(crystalline_core::reflection::REFLECTIONS_DIR));
        if folds && entry.path().is_dir() {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

/// Every file under `root/reflections` the layout backs up
/// (`PathClass::backs_up` with the Reflection in effect: pages, the pact,
/// threads and the Reflection's files, never a temp or stray file), by repo
/// path, less the hidden baselines under `.reflected/`: they are local state
/// for telling a person's change apart, and a restore takes the pages as
/// the baseline. A branch head that still holds one from an earlier backup
/// loses it with the next commit. A walk error is an error: an entry that
/// cannot be read must never look like a deleted one.
pub(crate) fn collect(
    root: &Path,
    subpath: Option<&str>,
) -> Result<BTreeMap<String, Vec<u8>>, RemoteError> {
    let layout = crystalline_core::DomainLayout::bare(crystalline_core::ReflectionMode::Effective);
    let prefix = subpath
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty());
    let mut out = BTreeMap::new();
    for dir in reflection_folders(root)? {
        for entry in WalkDir::new(&dir) {
            let entry = entry.map_err(|err| {
                let at = err
                    .path()
                    .map(|p| crystalline_core::slash_rel(root, p))
                    .unwrap_or_else(|| crystalline_core::reflection::REFLECTIONS_DIR.to_string());
                RemoteError::working_tree(
                    at,
                    err.into_io_error()
                        .unwrap_or_else(|| std::io::Error::other("the folder walk failed")),
                )
            })?;
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = crystalline_core::slash_rel(root, entry.path());
            if !backs_up_in(&layout, &rel) {
                continue;
            }
            let repo = match prefix {
                Some(sub) => format!("{sub}/{rel}"),
                None => rel.clone(),
            };
            let bytes = std::fs::read(entry.path())
                .map_err(|source| RemoteError::WorkingTree { path: rel, source })?;
            out.insert(repo, bytes);
        }
    }
    Ok(out)
}

/// Whether a backup carries the domain-relative path `rel`: the layout's
/// `backs_up` with the Reflection in effect, less the hidden baselines. The
/// one rule a backup collects by and a restore takes files back by.
pub(crate) fn backs_up(rel: &str) -> bool {
    let layout = crystalline_core::DomainLayout::bare(crystalline_core::ReflectionMode::Effective);
    backs_up_in(&layout, rel)
}

fn backs_up_in(layout: &crystalline_core::DomainLayout, rel: &str) -> bool {
    layout.classify(rel).backs_up() && !is_baseline(rel)
}

/// Whether the domain-relative path `rel` is a hidden baseline: a file
/// under `.reflected/` in the Reflection folder (any spelling of its name).
fn is_baseline(rel: &str) -> bool {
    rel.split_once('/').is_some_and(|(_, inner)| {
        matches!(
            crystalline_core::reflection::classify(inner),
            crystalline_core::reflection::ReflectionFile::Baseline { .. }
        ) || inner.starts_with(&format!("{}/", crystalline_core::reflection::BASELINE_DIR))
    })
}

/// What the last backup from here committed; empty before the first one, and
/// when the record cannot be read.
pub fn load(state_dir: &Path) -> BackupState {
    std::fs::read(state_dir.join(STATE_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(crate) fn save(state_dir: &Path, state: &BackupState) -> Result<(), RemoteError> {
    std::fs::create_dir_all(state_dir)?;
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| RemoteError::State(e.to_string()))?;
    // Through a temp file and a rename, so a crash mid-write leaves the old
    // state or the new one, never half of one.
    let tmp = state_dir.join(format!("{STATE_FILE}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, state_dir.join(STATE_FILE))?;
    Ok(())
}

/// Remember the files (paths below the Reflection folder) that stay on
/// [`BACKUP_BRANCH`] although the folder lacks them: they were too large to
/// restore, and a person was told that they stay. No backup removes them.
pub(crate) fn keep_on_branch<'a>(
    state_dir: &Path,
    paths: impl Iterator<Item = &'a str>,
) -> Result<(), RemoteError> {
    let mut kept = kept_on_branch(state_dir)?;
    let before = kept.len();
    kept.extend(paths.map(str::to_string));
    if kept.len() == before {
        return Ok(());
    }
    std::fs::create_dir_all(state_dir)?;
    let bytes = serde_json::to_vec_pretty(&kept).map_err(|e| RemoteError::State(e.to_string()))?;
    let tmp = state_dir.join(format!("{LARGE_FILE}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, state_dir.join(LARGE_FILE))?;
    Ok(())
}

/// What [`keep_on_branch`] remembers. A list that cannot be read is an error:
/// taking it for an empty one would remove the files.
fn kept_on_branch(state_dir: &Path) -> Result<BTreeSet<String>, RemoteError> {
    match std::fs::read(state_dir.join(LARGE_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            RemoteError::State(format!(
                "the list of files that stay on {BACKUP_BRANCH} cannot be read: {e}"
            ))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e.into()),
    }
}

/// Take the commit `head` of [`BACKUP_BRANCH`] for one of this server's, once:
/// the next guarded backup writes this server's files over it. For an admin
/// who decided that.
pub fn accept_head(state_dir: &Path, head: &str) -> Result<(), RemoteError> {
    let mut state = load(state_dir);
    state.v = 1;
    state.pending_head = Some(head.to_string());
    save(state_dir, &state)
}

/// The origin's subpath, trimmed, or `None` for the repository root.
fn prefix(spec: &OriginSpec) -> Option<&str> {
    spec.subpath
        .as_deref()
        .map(|s| s.trim_matches('/'))
        .filter(|s| !s.is_empty())
}

/// The repo path `path` below the Reflection folder of the domain at
/// `prefix` (the folder's own name in any case left off), or `None` when it
/// is not inside it.
fn inner_path<'a>(path: &'a str, prefix: Option<&str>) -> Option<&'a str> {
    let rest = match prefix {
        Some(sub) => path.strip_prefix(sub)?.strip_prefix('/')?,
        None => path,
    };
    let (first, inner) = rest.split_once('/')?;
    first
        .eq_ignore_ascii_case(crystalline_core::reflection::REFLECTIONS_DIR)
        .then_some(inner)
}

/// Whether the repo path `path` is inside the Reflection of the domain at
/// `prefix`: its first segment below the prefix folds to `reflections`.
fn is_ours(path: &str, prefix: Option<&str>) -> bool {
    let rest = match prefix {
        Some(sub) => path.strip_prefix(sub).and_then(|r| r.strip_prefix('/')),
        None => Some(path),
    };
    rest.and_then(|r| r.split('/').next()).is_some_and(|first| {
        first.eq_ignore_ascii_case(crystalline_core::reflection::REFLECTIONS_DIR)
    })
}

/// Whether the branch went from `saved` to `remote` without touching this
/// domain's Reflection. A comparison that fails or is cut short answers no,
/// so the caller rewrites every file rather than trusting a stale state.
async fn moved_by_others_only(
    provider: &dyn Provider,
    spec: &OriginSpec,
    saved: &str,
    remote: &str,
    prefix: Option<&str>,
) -> bool {
    provider
        .compare(spec, saved, remote)
        .await
        .is_ok_and(|cmp| untouched(&cmp, prefix))
}

/// Whether a whole comparison names no file of this domain's Reflection.
fn untouched(cmp: &CompareResult, prefix: Option<&str>) -> bool {
    !cmp.truncated
        && !cmp.files.iter().any(|change| {
            is_ours(&change.path, prefix)
                || matches!(&change.kind, crate::provider::ChangeKind::Renamed { previous } if is_ours(previous, prefix))
        })
}

/// Whether the files of this domain at `head` are the ones this instance put
/// there: `head` is the saved or the pending commit, or only other domains
/// changed something since. With neither of the two known, a branch without
/// any file of this domain holds nothing of another server either. A
/// comparison that cannot be made answers no, and one that failed on the way
/// is an error, so a short outage does not read as another server.
async fn is_own_head(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &BackupState,
    head: &str,
) -> Result<bool, RemoteError> {
    let own: Vec<&str> = [&state.head, &state.pending_head]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    if own.contains(&head) {
        return Ok(true);
    }
    let sub = prefix(spec);
    if own.is_empty() {
        let paths = crate::archive::tarball_paths(&provider.tarball(spec, head).await?)?;
        return Ok(!paths.iter().any(|path| is_ours(path, sub)));
    }
    for saved in own {
        match provider.compare(spec, saved, head).await {
            Ok(cmp) if untouched(&cmp, sub) => return Ok(true),
            // The commit is gone, or was never pushed.
            Ok(_) | Err(RemoteError::RepoNotFound { .. }) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// Commit what changed under `domain_root/reflections` since the last
/// backup to [`BACKUP_BRANCH`]. The state is saved only after the branch
/// moved, so a failure anywhere before leaves the next attempt to commit the
/// same change once.
///
/// `held` names files inside the Reflection (paths below `reflections/`)
/// the caller holds back: they are left out as if they were not on disk, so
/// a copy the branch head holds is removed from it (its history keeps it),
/// and they go out again on the first backup that no longer holds them.
pub async fn backup_reflections(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    message: &str,
    held: &BTreeSet<String>,
) -> Result<BackupOutcome, RemoteError> {
    let files = collect_backup(spec, domain_root)?;
    backup_collected(provider, spec, state_dir, message, files, held, false).await
}

/// The files a backup of the domain at `domain_root` pushes, by repo path,
/// with their bytes: what [`backup_reflections`] reads from disk. A caller
/// that decides what to hold back from the very bytes that go out reads
/// them here and hands them to [`backup_collected`].
pub fn collect_backup(
    spec: &OriginSpec,
    domain_root: &Path,
) -> Result<BTreeMap<String, Vec<u8>>, RemoteError> {
    collect(domain_root, spec.subpath.as_deref())
}

/// The path below the Reflection folder of the repo path `path` a backup of
/// `spec` collected, or `None` when it is not inside it.
pub fn reflection_path<'a>(spec: &OriginSpec, path: &'a str) -> Option<&'a str> {
    inner_path(path, prefix(spec))
}

/// Which of `files` (repo path and bytes) the last backup from here did not
/// carry in this very state: the ones a commit now would change.
pub fn changed_since_backup<'a>(
    state_dir: &Path,
    files: impl Iterator<Item = (&'a String, &'a Vec<u8>)>,
) -> BTreeSet<String> {
    let state = load(state_dir);
    files
        .filter(|(path, bytes)| state.files.get(*path) != Some(&crate::state::sha256_hex(bytes)))
        .map(|(path, _)| path.clone())
        .collect()
}

/// [`backup_reflections`] for `files` read already ([`collect_backup`]):
/// exactly these bytes go out, less `held`.
///
/// With `guard`, a branch another server changed this domain's files on is
/// not written over: the answer is [`BackupOutcome::HeadMoved`], and neither
/// the branch nor the saved state changes. Without it the backup writes over
/// whatever the branch holds.
pub async fn backup_collected(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state_dir: &Path,
    message: &str,
    mut files: BTreeMap<String, Vec<u8>>,
    held: &BTreeSet<String>,
    guard: bool,
) -> Result<BackupOutcome, RemoteError> {
    let mut state = load(state_dir);
    if !held.is_empty() {
        let sub = prefix(spec);
        files.retain(|path, _| !inner_path(path, sub).is_some_and(|inner| held.contains(inner)));
    }
    let hashes: BTreeMap<String, String> = files
        .iter()
        .map(|(p, b)| (p.clone(), crate::state::sha256_hex(b)))
        .collect();
    let remote_head = provider.branch_ref(spec, BACKUP_BRANCH).await?;
    if hashes == state.files && remote_head.is_some() && remote_head == state.head {
        return Ok(BackupOutcome::NothingToBackUp);
    }
    // A folder with nothing in it and no branch yet has nothing to start a
    // branch with: no commit, and no endless retry.
    if files.is_empty() && remote_head.is_none() {
        return Ok(BackupOutcome::NothingToBackUp);
    }
    if guard
        && let Some(head) = &remote_head
        && !is_own_head(provider, spec, &state, head).await?
    {
        return Ok(BackupOutcome::HeadMoved { head: head.clone() });
    }
    // A head this instance did not write (the state file was lost, a crash
    // came between the branch move and the state save, or the branch moved
    // under it) says nothing about what the branch holds, so every file is
    // written, not the difference against a stale state. A head that moved
    // only through another domain of the same repository (another subpath
    // shares the branch) left this domain's files as the state says, so the
    // difference is enough.
    let lost = match (&remote_head, &state.head) {
        (Some(remote), Some(saved)) if remote != saved => {
            !moved_by_others_only(provider, spec, saved, remote, prefix(spec)).await
        }
        (Some(_), None) => true,
        _ => false,
    };
    let mut writes = Vec::new();
    for (path, bytes) in &files {
        let fresh = remote_head.is_none() || lost || state.files.get(path) != hashes.get(path);
        if fresh {
            writes.push(TreeWrite {
                path: path.clone(),
                write: crate::ops::tree_content(provider, spec, bytes).await?,
            });
        }
    }
    let sha = match remote_head {
        None => {
            // A root tree: the branch starts with no parent and holds the
            // Reflection alone, so it never shares a file with the tracked
            // branch.
            let tree = provider.create_root_tree(spec, &writes).await?;
            let commit = provider.create_commit(spec, message, &tree, &[]).await?;
            state.pending_head = Some(commit.clone());
            save(state_dir, &state)?;
            provider.create_branch(spec, BACKUP_BRANCH, &commit).await?;
            commit
        }
        Some(head) => {
            // What goes: every file of this Reflection the head holds and
            // this backup does not send. A head this instance did not write
            // (a new home, a lost state) is listed, since the state says
            // nothing of it: a page an earlier home pushed and this one holds
            // back, or a baseline from before baselines stayed local, must
            // not stay on it. A delete goes out only for a path the head
            // holds, never a delete of nothing.
            //
            // A file too large to restore stays. With the list of them lost
            // too, its size tells, unless the caller holds it back.
            let sub = prefix(spec);
            let mut stays = kept_on_branch(state_dir)?;
            // One this server has by now is a file like any other.
            for path in hashes.keys() {
                stays.remove(inner_path(path, sub).unwrap_or(path));
            }
            let large = |path: &str, bytes: u64| {
                bytes > crate::changes::MAX_SHARED_FILE_BYTES
                    && !inner_path(path, sub).is_some_and(|inner| held.contains(inner))
            };
            let mut gone: Vec<String> = if lost {
                crate::archive::tarball_sizes(&provider.tarball(spec, &head).await?)?
                    .into_iter()
                    .filter(|(path, bytes)| {
                        is_ours(path, sub) && !hashes.contains_key(path) && !large(path, *bytes)
                    })
                    .map(|(path, _)| path)
                    .collect()
            } else {
                state
                    .files
                    .keys()
                    .filter(|p| !hashes.contains_key(*p))
                    .cloned()
                    .collect()
            };
            gone.retain(|path| !inner_path(path, sub).is_some_and(|inner| stays.contains(inner)));
            for path in gone {
                writes.push(TreeWrite {
                    path,
                    write: TreeContent::Delete,
                });
            }
            if writes.is_empty() {
                // The state lagged the folder only in what it recorded: no
                // commit for nothing; the state catches up.
                state.v = 1;
                state.head = Some(head);
                state.files = hashes;
                state.pending_head = None;
                save(state_dir, &state)?;
                return Ok(BackupOutcome::NothingToBackUp);
            }
            let tree = provider.create_tree(spec, &head, &writes).await?;
            let commit = provider
                .create_commit(spec, message, &tree, std::slice::from_ref(&head))
                .await?;
            state.pending_head = Some(commit.clone());
            save(state_dir, &state)?;
            provider
                .update_branch(spec, BACKUP_BRANCH, &commit, false)
                .await?;
            commit
        }
    };
    state.v = 1;
    state.head = Some(sha.clone());
    state.files = hashes;
    state.pending_head = None;
    save(state_dir, &state)?;
    Ok(BackupOutcome::Committed {
        sha,
        files: writes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_paths_carry_the_subpath_and_never_the_hidden_baseline() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for rel in [
            "reflections/a.md",
            "reflections/a.threads.md",
            "reflections/.reflected/a.md",
            "reflections/.a.md.tmp",
            "notes/engram.md",
        ] {
            let abs = root.join(rel);
            std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
            std::fs::write(abs, rel).unwrap();
        }
        let files = collect(root, Some("kb/eng")).unwrap();
        let paths: Vec<&str> = files.keys().map(String::as_str).collect();
        assert_eq!(
            paths,
            ["kb/eng/reflections/a.md", "kb/eng/reflections/a.threads.md"],
            "the layout's backs_up less the baselines: a temp file no, the hidden baseline no"
        );
        let root_files = collect(root, None).unwrap();
        assert!(
            root_files.keys().all(|p| p.starts_with("reflections/")),
            "never an engram"
        );
    }

    #[test]
    fn a_folder_spelled_with_capitals_is_backed_up_in_its_own_spelling() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("Reflections/.reflected")).unwrap();
        std::fs::write(root.join("Reflections/a.md"), "# A\n").unwrap();
        std::fs::write(root.join("Reflections/.reflected/a.md"), "# A\n").unwrap();
        std::fs::create_dir_all(root.join("reflectionsx")).unwrap();
        std::fs::write(root.join("reflectionsx/b.md"), "# B\n").unwrap();
        let files = collect(root, None).unwrap();
        let paths: Vec<&str> = files.keys().map(String::as_str).collect();
        assert_eq!(paths, ["Reflections/a.md"]);
    }

    #[test]
    fn only_paths_inside_the_domains_reflection_are_its_own() {
        assert!(is_ours("reflections/a.md", None));
        assert!(is_ours("Reflections/a.md", None));
        assert!(is_ours("kb/eng/reflections/a.md", Some("kb/eng")));
        assert!(!is_ours("kb/ops/reflections/a.md", Some("kb/eng")));
        assert!(!is_ours("kb/eng/notes/a.md", Some("kb/eng")));
        assert!(!is_ours("kb/engx/reflections/a.md", Some("kb/eng")));
        assert!(!is_ours("kb/eng/reflections/a.md", None));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_fails_the_backup() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("reflections/locked")).unwrap();
        std::fs::write(root.join("reflections/locked/a.md"), "x").unwrap();
        std::fs::set_permissions(
            root.join("reflections/locked"),
            std::fs::Permissions::from_mode(0o000),
        )
        .unwrap();
        // A user the permissions do not stop (root) reads everything; then
        // there is nothing to prove.
        let enforced = std::fs::read_dir(root.join("reflections/locked")).is_err();
        let result = collect(root, None);
        std::fs::set_permissions(
            root.join("reflections/locked"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        if enforced {
            assert!(
                result.is_err(),
                "an unreadable folder is an error, never an empty one"
            );
        }
    }
}

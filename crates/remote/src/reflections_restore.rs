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
//!
//! An admin can also have a folder with files replaced from the backup. The
//! steps then are [`begin`], [`fetch`], [`set_aside`], [`replace`], the index
//! pass and [`finish`]; [`put_back`] ends it with the old folder instead.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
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

impl Fetched {
    /// The head of [`BACKUP_BRANCH`] it was read at, `None` when there is no
    /// branch.
    pub fn commit(&self) -> Option<&str> {
        self.commit.as_deref()
    }

    /// Whether there is nothing of this domain to restore. [`replace`]
    /// refuses such a backup.
    pub fn is_empty(&self) -> bool {
        self.branch.is_empty()
    }

    /// The files by their path below the Reflection folder. A path that
    /// could leave the folder is refused, and so are two folders of the
    /// name, whose files would land on each other.
    fn by_inner_path(&self, spec: &OriginSpec) -> Result<BTreeMap<String, &[u8]>, RemoteError> {
        let mut files = BTreeMap::new();
        for (repo, bytes) in &self.branch {
            let inner = reflections_backup::reflection_path(spec, repo)
                .filter(|inner| crate::provision_bundle::safe_relative(inner))
                .ok_or_else(|| {
                    RemoteError::Refused(format!(
                        "the backup branch {BACKUP_BRANCH} holds the path '{repo}', which cannot be restored"
                    ))
                })?;
            if files.insert(inner.to_string(), bytes.as_slice()).is_some() {
                return Err(RemoteError::Refused(format!(
                    "the backup branch {BACKUP_BRANCH} holds '{inner}' in two folders whose names differ only in case; remove one of them there, then try again"
                )));
            }
        }
        Ok(files)
    }
}

/// What a [`replace`] would change. Every path is one below the Reflection
/// folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// The files the folder holds and the backup does not. The pages a
    /// caller holds back are among them.
    pub only_here: Vec<String>,
    /// The files both hold with different contents.
    pub differs: Vec<String>,
    /// The files too large to restore.
    pub too_large: Vec<SkippedLarge>,
    /// How many files the backup would restore.
    pub files: usize,
    /// The commit of the backup.
    pub commit: Option<String>,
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

/// Download [`BACKUP_BRANCH`] and keep what it holds of this domain's
/// Reflection. Nothing is written, so a caller has the whole backup in hand
/// before it touches a file.
pub async fn fetch(provider: &dyn Provider, spec: &OriginSpec) -> Result<Fetched, RemoteError> {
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
    Ok(Fetched {
        commit: Some(commit),
        branch,
        skipped_large,
    })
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
    let fetched = fetch(provider, spec).await?;
    // The folder as the domain spells it on disk; with none there, as the
    // backup spells it, so the next backup reads the same paths.
    let disk_folder = disk_folder(domain_root);
    for (repo, content) in &fetched.branch {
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
        let baseline = seed_for(inner, content);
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
    Ok(fetched)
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
                    pending_head: None,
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

/// Compare the Reflection folder of the domain at `root` with a backup.
/// Nothing is written.
pub fn difference(
    spec: &OriginSpec,
    root: &Path,
    fetched: &Fetched,
) -> Result<Difference, RemoteError> {
    let wanted = fetched.by_inner_path(spec)?;
    let mut diff = Difference {
        only_here: Vec::new(),
        differs: Vec::new(),
        too_large: fetched.skipped_large.clone(),
        files: wanted.len(),
        commit: fetched.commit.clone(),
    };
    let Some(folder) = LiveFolder::find(root)? else {
        return Ok(diff);
    };
    let live = folder.files()?;
    let mut names: BTreeSet<&str> = wanted.keys().map(String::as_str).collect();
    names.extend(fetched.skipped_large.iter().map(|l| l.path.as_str()));
    let respelled = folder.respelled(&live, &names);
    for inner in &live {
        if !is_backed_up(inner) {
            continue;
        }
        let name = respelled.get(inner).unwrap_or(inner);
        match wanted.get(name) {
            Some(bytes) if folder.read(inner)?.as_deref() != Some(*bytes) => {
                diff.differs.push(inner.clone());
            }
            Some(_) => {}
            None if names.contains(name.as_str()) => {}
            None => diff.only_here.push(inner.clone()),
        }
    }
    Ok(diff)
}

/// A fresh name for a copy of the old folder: the time in UTC and eight hex
/// digits, so two in the same second differ. Save it in the takeover record
/// before [`set_aside`] gets it, and take a new one for every new takeover
/// or restore.
pub fn set_aside_name() -> String {
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    format!("{}-{suffix}", crystalline_core::time::now().compact_z())
}

/// Where the copy `name` is: the folder in its own spelling, and beside it
/// what was found changed later ([`replace`], [`put_back`]).
pub fn set_aside_path(state_dir: &Path, name: &str) -> PathBuf {
    state_dir.join(SET_ASIDE_DIR).join(name)
}

/// Copy the whole Reflection folder of the domain at `root`, its hidden
/// baselines included, to [`set_aside_path`]. Every file is read back and
/// compared by hash, and the copy counts as finished only when its listing is
/// written, the last step. A copy a crash left without one is completed from
/// the folder, which [`replace`] has not touched then. A finished copy is
/// left alone, because the folder may be half replaced by now.
///
/// A symbolic link in the folder is not followed and not copied. A folder
/// that is not there gives a finished copy without files.
pub fn set_aside(root: &Path, state_dir: &Path, name: &str) -> Result<(), RemoteError> {
    if SetAside::open(state_dir, name)?.is_some() {
        return Ok(());
    }
    let mut aside = SetAside {
        dir: set_aside_path(state_dir, name),
        listing: Listing {
            v: 1,
            folder: None,
            files: BTreeMap::new(),
        },
    };
    std::fs::create_dir_all(&aside.dir)?;
    if let Some(folder) = LiveFolder::find(root)? {
        aside.listing.folder = Some(folder.name.clone());
        remove_stale_temps(&aside.dir);
        for inner in folder.files()? {
            let Some(bytes) = folder.read(&inner)? else {
                continue;
            };
            write_durable(&aside.copy_of(&inner), &bytes)?;
            aside
                .listing
                .files
                .insert(inner, crate::state::sha256_hex(&bytes));
        }
        // Once more when all are there: on a disk that folds case, a later
        // file can land on an earlier one.
        for inner in aside.listing.files.keys() {
            aside.read(inner)?;
        }
    }
    let listing =
        serde_json::to_vec_pretty(&aside.listing).map_err(|e| RemoteError::State(e.to_string()))?;
    write_durable(&aside.dir.join(LISTING_FILE), &listing)
}

/// Make the Reflection folder of the domain at `root` read as the backup,
/// file by file. The marker ([`begin`]) must be on disk and the old folder
/// set aside under `name` ([`set_aside`]). A backup that holds nothing of
/// this domain is refused, and nothing changes.
///
/// Every file of the backup is written and read back before the first one is
/// deleted. Then the files the backup lacks go, and the baselines of pages
/// that are gone. A file that reads as in the backup already is not touched,
/// nor is its baseline; a changed page gets the baseline seeded from its new
/// text. `keep` names files (paths below the folder) that stay as they are:
/// the pages the caller holds back from the backup, their threads and their
/// files. The local copy of a file too large to restore stays too, and so
/// does a stray file no backup carries.
///
/// A file changed here after it was set aside has no copy yet: it is copied
/// beside the set-aside folder before it is written over or deleted. Nothing
/// goes through a symbolic link: one in the way is refused before the first
/// write. Stopped at any point, the same call again ends in the same folder.
pub fn replace(
    spec: &OriginSpec,
    root: &Path,
    state_dir: &Path,
    name: &str,
    fetched: &Fetched,
    keep: &BTreeSet<String>,
) -> Result<(), RemoteError> {
    let wanted = fetched.by_inner_path(spec)?;
    let Some(repo) = fetched.branch.keys().next() else {
        return Err(RemoteError::Refused(format!(
            "the backup branch {BACKUP_BRANCH} holds nothing of this domain's Reflection, so nothing is replaced"
        )));
    };
    if !is_pending(state_dir) {
        return Err(RemoteError::State(
            "a Reflection was to be replaced without the marker of a restore".to_string(),
        ));
    }
    let Some(aside) = SetAside::open(state_dir, name)? else {
        return Err(RemoteError::State(
            "a Reflection was to be replaced before the old folder was set aside".to_string(),
        ));
    };
    let folder = match LiveFolder::find(root)? {
        Some(folder) => folder,
        None => LiveFolder::named(root, repo_folder(spec, repo)),
    };
    remove_stale_temps(&folder.path());

    let live = folder.files()?;
    let mut names: BTreeSet<&str> = wanted.keys().map(String::as_str).collect();
    let on_disk: BTreeMap<String, String> = folder
        .respelled(&live, &names)
        .into_iter()
        .map(|(live, name)| (name, live))
        .collect();
    // A held page the folder does not have comes from the backup like any
    // other.
    let written: BTreeMap<&str, &[u8]> = wanted
        .iter()
        .filter(|(inner, _)| {
            let here = on_disk.get(*inner).unwrap_or(inner);
            !(live.contains(here) && (keep.contains(here) || keep.contains(*inner)))
        })
        .map(|(inner, bytes)| (inner.as_str(), *bytes))
        .collect();
    for inner in written.keys() {
        folder.writable(inner)?;
        folder.writable(&crystalline_core::reflection::baseline_path(inner))?;
    }

    for (inner, bytes) in &written {
        if folder.read(inner)?.as_deref() == Some(*bytes) {
            continue;
        }
        // The baseline first: a page that still differs tells the next
        // attempt to do both again. An empty one stands for none until the
        // deletes below.
        let baseline = crystalline_core::reflection::baseline_path(inner);
        let seed = seed_for(inner, bytes);
        if !seed.is_empty() || folder.read(&baseline)?.is_some() {
            folder.put(&aside, &baseline, seed.as_bytes())?;
        }
        folder.put(&aside, inner, bytes)?;
    }
    let written_names: BTreeSet<&str> = written.keys().copied().collect();
    folder.respell(&written_names)?;
    for (inner, bytes) in &written {
        folder.check(inner, &crate::state::sha256_hex(bytes))?;
    }

    let live = folder.files()?;
    names.extend(keep.iter().map(String::as_str));
    names.extend(fetched.skipped_large.iter().map(|l| l.path.as_str()));
    let respelled = folder.respelled(&live, &names);
    for inner in &live {
        if is_backed_up(inner) && !names.contains(inner.as_str()) && !respelled.contains_key(inner)
        {
            folder.remove(&aside, inner)?;
        }
    }
    let empty = crate::state::sha256_hex(b"");
    for inner in &live {
        let crystalline_core::reflection::ReflectionFile::Baseline { of } =
            crystalline_core::reflection::classify(inner)
        else {
            continue;
        };
        // Asked of the disk and not of the listing: a page may be spelled in
        // another case than its baseline, or be a link.
        let gone = std::fs::symlink_metadata(join_inner(&folder.path(), &of))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        let dropped = written.contains_key(of.as_str())
            && aside.listing.files.get(inner) != Some(&empty)
            && folder.read(inner)?.is_some_and(|b| b.is_empty());
        if gone || dropped {
            folder.remove(&aside, inner)?;
        }
    }
    Ok(())
}

/// Give the domain at `root` the folder that was set aside under `name`
/// again: its exact bytes, baselines included, and none of the files that
/// came since. The copy stays, and what this writes over or removes is
/// copied beside it first. A copy that was never finished means that
/// [`replace`] never began, so the folder is still the old one and nothing
/// happens. The whole copy is checked before the first write. Stopped at any
/// point, the same call again ends in the same folder.
pub fn put_back(root: &Path, state_dir: &Path, name: &str) -> Result<(), RemoteError> {
    let Some(aside) = SetAside::open(state_dir, name)? else {
        return Ok(());
    };
    let folder = match (LiveFolder::find(root)?, &aside.listing.folder) {
        (Some(folder), _) => folder,
        (None, Some(name)) => LiveFolder::named(root, name.clone()),
        (None, None) => return Ok(()),
    };
    for inner in aside.listing.files.keys() {
        aside.read(inner)?;
        folder.writable(inner)?;
    }
    remove_stale_temps(&folder.path());
    for inner in aside.listing.files.keys() {
        folder.put(&aside, inner, &aside.read(inner)?)?;
    }
    let names: BTreeSet<&str> = aside.listing.files.keys().map(String::as_str).collect();
    folder.respell(&names)?;
    for (inner, hash) in &aside.listing.files {
        folder.check(inner, hash)?;
    }
    let live = folder.files()?;
    let respelled = folder.respelled(&live, &names);
    for inner in &live {
        let ours = crystalline_core::reflection::classify(inner)
            != crystalline_core::reflection::ReflectionFile::Other;
        if ours && !names.contains(inner.as_str()) && !respelled.contains_key(inner) {
            folder.remove(&aside, inner)?;
        }
    }
    Ok(())
}

/// Whether a backup carries `inner`, a path below the Reflection folder.
fn is_backed_up(inner: &str) -> bool {
    reflections_backup::backs_up(&crystalline_core::reflection::domain_rel(inner))
}

/// The baseline a restored file starts with, empty for none: see
/// [`fetch_and_write`].
fn seed_for(inner: &str, bytes: &[u8]) -> String {
    match (
        crystalline_core::reflection::classify(inner),
        std::str::from_utf8(bytes),
    ) {
        (crystalline_core::reflection::ReflectionFile::Page(_), Ok(text)) => {
            crystalline_core::reflection::seed_baseline(text)
        }
        _ => String::new(),
    }
}

/// The folder in the origin state that holds the copies.
const SET_ASIDE_DIR: &str = "reflections-set-aside";

/// The listing of a copy, written last: with it the copy is finished.
const LISTING_FILE: &str = "complete.json";

/// The folder beside a copy for files changed after it was made.
const LATER_DIR: &str = "later";

/// What a finished copy holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Listing {
    v: u32,
    /// The Reflection folder's name, `None` when there was no folder.
    #[serde(default)]
    folder: Option<String>,
    /// Path below the folder to SHA-256.
    #[serde(default)]
    files: BTreeMap<String, String>,
}

/// One copy of the old folder.
struct SetAside {
    dir: PathBuf,
    listing: Listing,
}

impl SetAside {
    /// The finished copy `name`, or `None` when there is none or it is not
    /// finished. A listing that cannot be read is an error: taking it for an
    /// unfinished copy would copy a half replaced folder over the old one.
    fn open(state_dir: &Path, name: &str) -> Result<Option<SetAside>, RemoteError> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(RemoteError::State(format!(
                "'{name}' is no name of a set-aside Reflection"
            )));
        }
        let dir = set_aside_path(state_dir, name);
        let bytes = match std::fs::read(dir.join(LISTING_FILE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let listing: Listing = serde_json::from_slice(&bytes).map_err(|e| {
            RemoteError::State(format!(
                "the listing of the set-aside Reflection {name} cannot be read: {e}"
            ))
        })?;
        if let Some(bad) = listing
            .files
            .keys()
            .chain(&listing.folder)
            .find(|path| !crate::provision_bundle::safe_relative(path))
        {
            return Err(RemoteError::State(format!(
                "the listing of the set-aside Reflection {name} holds the path '{bad}'"
            )));
        }
        Ok(Some(SetAside { dir, listing }))
    }

    /// Where the copy of `inner` is.
    fn copy_of(&self, inner: &str) -> PathBuf {
        let folder = self.listing.folder.as_deref();
        join_inner(
            &self
                .dir
                .join(folder.unwrap_or(crystalline_core::reflection::REFLECTIONS_DIR)),
            inner,
        )
    }

    /// The copy of `inner`, when it still reads as listed.
    fn read(&self, inner: &str) -> Result<Vec<u8>, RemoteError> {
        let path = self.copy_of(inner);
        let bytes = std::fs::read(&path)
            .map_err(|e| RemoteError::working_tree(path.display().to_string(), e))?;
        if self.listing.files.get(inner) != Some(&crate::state::sha256_hex(&bytes)) {
            return Err(RemoteError::State(format!(
                "the copy of the Reflection at {} does not read as it was set aside",
                path.display()
            )));
        }
        Ok(bytes)
    }

    /// Make sure `bytes`, which are about to leave the folder at `inner`,
    /// have a copy here: the one set aside, or a new one beside it.
    fn hold(&self, inner: &str, bytes: &[u8]) -> Result<(), RemoteError> {
        let hash = crate::state::sha256_hex(bytes);
        let copied = self
            .listing
            .files
            .iter()
            .any(|(at, listed)| *listed == hash && self.read(at).is_ok());
        if bytes.is_empty() || copied {
            return Ok(());
        }
        // Two versions of one file go into two folders.
        for n in 1..1000 {
            let base = match n {
                1 => self.dir.join(LATER_DIR),
                n => self.dir.join(format!("{LATER_DIR}-{n}")),
            };
            let at = join_inner(&base, inner);
            match std::fs::read(&at) {
                Ok(there) if there == bytes => return Ok(()),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return write_durable(&at, bytes);
                }
                Err(e) => return Err(RemoteError::working_tree(at.display().to_string(), e)),
            }
        }
        Err(RemoteError::State(format!(
            "too many versions of '{inner}' beside the set-aside Reflection"
        )))
    }
}

/// The Reflection folder of a domain on disk. It never goes through a
/// symbolic link below the domain's root.
struct LiveFolder {
    root: PathBuf,
    name: String,
}

impl LiveFolder {
    /// The folder as the domain at `root` spells it, if there is one.
    fn find(root: &Path) -> Result<Option<LiveFolder>, RemoteError> {
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(RemoteError::working_tree(".", e)),
        };
        let mut found: Option<LiveFolder> = None;
        for entry in entries {
            let entry = entry.map_err(|e| RemoteError::working_tree(".", e))?;
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !name.eq_ignore_ascii_case(crystalline_core::reflection::REFLECTIONS_DIR) {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|e| RemoteError::working_tree(name.clone(), e))?;
            if kind.is_symlink() {
                return Err(in_the_way(&name, "a link"));
            }
            if !kind.is_dir() {
                continue;
            }
            if let Some(other) = &found {
                return Err(RemoteError::Refused(format!(
                    "the domain holds the folders '{}' and '{name}', whose names differ only in case; keep one of them, then try again",
                    other.name
                )));
            }
            found = Some(LiveFolder::named(root, name));
        }
        Ok(found)
    }

    fn named(root: &Path, name: String) -> LiveFolder {
        LiveFolder {
            root: root.to_path_buf(),
            name,
        }
    }

    fn path(&self) -> PathBuf {
        self.root.join(&self.name)
    }

    /// `inner` as the domain names it, for an error.
    fn label(&self, inner: &str) -> String {
        format!("{}/{inner}", self.name)
    }

    /// Every regular file by its path below the folder, less the temp files
    /// of a stopped restore. A name that is not UTF-8 is an error: it has no
    /// path here, so the file could not be told from one that is gone.
    fn files(&self) -> Result<BTreeSet<String>, RemoteError> {
        let base = self.path();
        let mut out = BTreeSet::new();
        match std::fs::symlink_metadata(&base) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(RemoteError::working_tree(self.name.clone(), e)),
        }
        for entry in walkdir::WalkDir::new(&base) {
            let entry = entry.map_err(|e| {
                let at = e.path().unwrap_or(&base).display().to_string();
                RemoteError::working_tree(
                    at,
                    e.into_io_error()
                        .unwrap_or_else(|| std::io::Error::other("the folder walk failed")),
                )
            })?;
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry.path().strip_prefix(&base).unwrap_or(entry.path());
            if rel.to_str().is_none() {
                return Err(RemoteError::Refused(format!(
                    "the name of the file {} is not UTF-8 text; rename it, then try again",
                    entry.path().display()
                )));
            }
            if !entry.file_name().to_str().is_some_and(is_temp_name) {
                out.insert(crystalline_core::slash_rel(&base, entry.path()));
            }
        }
        Ok(out)
    }

    /// The path of `inner`, when no link and no folder is in the way of
    /// reading or writing a file there.
    fn writable(&self, inner: &str) -> Result<PathBuf, RemoteError> {
        let mut path = self.root.clone();
        let mut at = String::new();
        let segments: Vec<&str> = std::iter::once(self.name.as_str())
            .chain(inner.split('/'))
            .collect();
        for (k, segment) in segments.iter().enumerate() {
            path.push(segment);
            if k > 0 {
                at.push('/');
            }
            at.push_str(segment);
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(RemoteError::working_tree(at, e)),
            };
            let last = k + 1 == segments.len();
            if meta.file_type().is_symlink() {
                return Err(in_the_way(&at, "a link"));
            }
            if last && !meta.is_file() {
                return Err(in_the_way(&at, "a folder"));
            }
            if !last && !meta.is_dir() {
                return Err(in_the_way(&at, "a file"));
            }
        }
        Ok(path)
    }

    fn read(&self, inner: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        match std::fs::read(self.writable(inner)?) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(RemoteError::working_tree(self.label(inner), e)),
        }
    }

    /// Give `inner` these bytes, unless it has them. What it held has a copy
    /// first.
    fn put(&self, aside: &SetAside, inner: &str, bytes: &[u8]) -> Result<(), RemoteError> {
        match self.read(inner)? {
            Some(there) if there == bytes => return Ok(()),
            Some(there) => aside.hold(inner, &there)?,
            None => {}
        }
        write_atomic(&self.writable(inner)?, bytes)
            .map_err(|e| RemoteError::working_tree(self.label(inner), e))
    }

    /// Delete `inner`, which has a copy first, and the folders that are empty
    /// without it.
    fn remove(&self, aside: &SetAside, inner: &str) -> Result<(), RemoteError> {
        let Some(there) = self.read(inner)? else {
            return Ok(());
        };
        aside.hold(inner, &there)?;
        let path = self.writable(inner)?;
        std::fs::remove_file(&path).map_err(|e| RemoteError::working_tree(self.label(inner), e))?;
        let base = self.path();
        for dir in path.ancestors().skip(1).take_while(|dir| *dir != base) {
            // Only an empty folder can be removed this way.
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
        }
        Ok(())
    }

    /// An error unless `inner` reads with this hash.
    fn check(&self, inner: &str, hash: &str) -> Result<(), RemoteError> {
        match self.read(inner)? {
            Some(bytes) if crate::state::sha256_hex(&bytes) == hash => Ok(()),
            _ => Err(RemoteError::Refused(format!(
                "'{}' does not read as it was written, perhaps because another file has the same name in another case; nothing was deleted",
                self.label(inner)
            ))),
        }
    }

    /// The files of `live` that are one of `names` under another spelling,
    /// with that name: on a disk that folds case or accents both open the
    /// same file, so the one must not be deleted for the other.
    fn respelled(
        &self,
        live: &BTreeSet<String>,
        names: &BTreeSet<&str>,
    ) -> BTreeMap<String, String> {
        let base = self.path();
        let mut out = BTreeMap::new();
        for name in names {
            let at = join_inner(&base, name);
            if live.contains(*name) || std::fs::symlink_metadata(&at).is_err() {
                continue;
            }
            let same = live.iter().find(|inner| {
                !names.contains(inner.as_str())
                    && same_file::is_same_file(join_inner(&base, inner), &at).unwrap_or(false)
            });
            if let Some(inner) = same {
                out.insert(inner.clone(), name.to_string());
            }
        }
        out
    }

    /// Give every file of `names` that name on disk, where it is spelled in
    /// another case, so the next backup reads the same paths.
    fn respell(&self, names: &BTreeSet<&str>) -> Result<(), RemoteError> {
        let base = self.path();
        for (inner, name) in self.respelled(&self.files()?, names) {
            let mut dir = base.clone();
            for (old, new) in inner.split('/').zip(name.split('/')) {
                let (from, to) = (dir.join(old), dir.join(new));
                // An earlier file can have renamed the folder already.
                if old != new && same_file::is_same_file(&from, &to).unwrap_or(false) {
                    std::fs::rename(&from, &to)
                        .map_err(|e| RemoteError::working_tree(self.label(&inner), e))?;
                }
                dir = to;
            }
        }
        Ok(())
    }
}

/// The refusal for something at `path` that a restore would have to go
/// through.
fn in_the_way(path: &str, what: &str) -> RemoteError {
    RemoteError::Refused(format!(
        "'{path}' is {what}, so the Reflection cannot be restored there; move it away, then try again"
    ))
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
        } else if kind.is_file() && entry.file_name().to_str().is_some_and(is_temp_name) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The end of a restore's temp file name.
const TEMP_SUFFIX: &str = ".restore.tmp";

fn is_temp_name(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(TEMP_SUFFIX)
}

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
    write_through_temp(path, bytes, false)
}

/// [`write_atomic`] for a set-aside copy: on disk before the rename, so a
/// power loss leaves no finished copy with empty files, and read back.
fn write_durable(path: &Path, bytes: &[u8]) -> Result<(), RemoteError> {
    let failed = |e| RemoteError::working_tree(path.display().to_string(), e);
    write_through_temp(path, bytes, true).map_err(failed)?;
    if std::fs::read(path).map_err(failed)? != bytes {
        return Err(RemoteError::State(format!(
            "the copy at {} does not read as it was written",
            path.display()
        )));
    }
    Ok(())
}

fn write_through_temp(path: &Path, bytes: &[u8], sync: bool) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("a file to restore has no folder"))?;
    std::fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("restore");
    let tmp = parent.join(format!(".{name}{TEMP_SUFFIX}"));
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    if sync {
        file.sync_all()?;
    }
    drop(file);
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
                pending_head: None,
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

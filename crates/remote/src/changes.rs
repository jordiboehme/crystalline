//! Local change detection: what a domain's working tree looks like relative
//! to the base snapshot recorded in [`crate::state::OriginState::files`].
//!
//! [`detect_local_changes`] walks the domain root exactly the way
//! `crystalline_index::sync` walks it for indexing (the same hidden-file
//! filter, the same SHA-256 hex encoding) except that every non-hidden file
//! is included regardless of extension: assets, `.crystalline.yaml` and any
//! other file that lives alongside the engrams travels with the domain, not
//! just markdown. Which paths take part at all is one predicate,
//! `participates_in_change_detection`, asked of the walk and of the base
//! snapshot alike. Detection writes nothing and reads nothing but the
//! files it walks and, for the domain's own generated-index policy, its
//! `MANIFEST.md`; the caller decides what to do with the result (open a
//! share proposal, warn about files too large to share).
//!
//! A walk made for a report may take the digest of a file that did not move
//! from the domain's [`crate::digests::DigestMemory`]. Each walk says so with
//! its [`Digests`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

use crystalline_core::file_stat::StatKey;
use crystalline_core::{DomainLayout, GeneratedIndexes, ReflectionMode};
use walkdir::{DirEntry, WalkDir};

use crate::digests::{Digests, Recall};
use crate::error::RemoteError;
use crate::state::{BaseStamp, sha256_hex};
use crate::walk::WalkContext;

/// Files larger than this are never hashed or shared: they are reported in
/// [`LocalChanges::skipped_large`] instead of being treated as a change.
pub const MAX_SHARED_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// One local change relative to the base snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalChange {
    /// A file present on disk with no entry in the base snapshot.
    Added {
        /// The file's path, relative to the domain root, forward-slash
        /// normalized.
        path: String,
        /// The SHA-256 hex digest of the file's current content.
        sha256: String,
    },
    /// A file present on disk whose content no longer matches its base
    /// snapshot entry.
    Modified {
        /// The file's path, relative to the domain root, forward-slash
        /// normalized.
        path: String,
        /// The SHA-256 hex digest of the file's current content.
        sha256: String,
    },
    /// A file recorded in the base snapshot that is no longer on disk.
    Deleted {
        /// The file's path, relative to the domain root, forward-slash
        /// normalized.
        path: String,
    },
}

impl LocalChange {
    /// The path this change concerns, whichever variant it is.
    pub fn path(&self) -> &str {
        match self {
            LocalChange::Added { path, .. } => path,
            LocalChange::Modified { path, .. } => path,
            LocalChange::Deleted { path } => path,
        }
    }

    /// Whether this change is a generated directory index rather than
    /// knowledge somebody wrote.
    ///
    /// An index refresh rides along with a share in a domain that declares
    /// `generated_indexes: shared`, and it is derived from the files beside it
    /// and says nothing on its own. Every surface that counts unshared work to decide whether
    /// to offer sharing at all leaves these out, and every surface that lists
    /// what a share carries draws them as one quiet line rather than among the
    /// engrams.
    pub fn is_generated_index(&self) -> bool {
        crystalline_core::is_index_path(self.path())
    }
}

/// The result of comparing a domain's working tree against its base
/// snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalChanges {
    /// Every detected change, sorted by path. Walk order differs per
    /// filesystem and classification does not all happen during the walk
    /// anyway, so the paths' own order is the only stable one.
    pub changes: Vec<LocalChange>,
    /// Files skipped for exceeding [`MAX_SHARED_FILE_BYTES`], with their
    /// sizes in bytes.
    pub skipped_large: Vec<(String, u64)>,
    /// For every base-snapshot path the walk found on disk under a spelling
    /// that differs only in case, that spelling on disk. Keyed by the base's
    /// spelling, which is the one every change, every proposal and every
    /// snapshot record uses. Read it through [`LocalChanges::disk_path`].
    ///
    /// This map is the difference between a path a share can name and a path a
    /// share can open. A case-only difference is reported at the base spelling
    /// so what travels upstream is the name the repository already knows, and
    /// on a case-insensitive filesystem that name happens to open the file too.
    /// On a case-sensitive one it does not, and without this map every read
    /// behind such a change would fail with a bare `No such file or directory`
    /// naming a path the user cannot see.
    ///
    /// Every adoption is recorded, including the ones that produced no change
    /// at all, so a later replay of a recorded layer can resolve a path it was
    /// handed as well.
    pub disk_paths: BTreeMap<String, String>,
}

impl LocalChanges {
    /// How many changes are knowledge somebody wrote: everything except a
    /// generated directory index.
    ///
    /// This is the number that decides whether a domain has anything to say -
    /// the count `status` reports, the one a share button and a picker badge
    /// read. A domain whose only difference from its origin is a handful of
    /// refreshed listings has nothing to say, and offering to share it would be
    /// offering churn.
    pub fn substantive_count(&self) -> usize {
        self.substantive().count()
    }

    /// How many changes are generated directory indexes, the other half of
    /// [`Self::substantive_count`]. What the surfaces render as one line.
    pub fn index_count(&self) -> usize {
        self.changes
            .iter()
            .filter(|c| c.is_generated_index())
            .count()
    }

    /// The changes somebody wrote, in path order: every entry except a
    /// generated listing. What every surface of the local-changes feature
    /// lists, diffs and discards; a listing follows the domain's own
    /// configuration silently and is never named by any of them.
    pub fn substantive(&self) -> impl Iterator<Item = &LocalChange> {
        self.changes.iter().filter(|c| !c.is_generated_index())
    }

    /// Where to actually open `reported` on this machine.
    ///
    /// Every caller that reads a file behind a change must go through this
    /// rather than joining the reported path onto the domain root: a change
    /// whose spelling on disk differs only in case is reported at the base's
    /// spelling, and on a case-sensitive filesystem that spelling opens
    /// nothing. Identity for every other path, which is nearly all of them.
    pub fn disk_path<'a>(&'a self, reported: &'a str) -> &'a str {
        self.disk_paths
            .get(reported)
            .map(String::as_str)
            .unwrap_or(reported)
    }
}

/// Detects local changes in `domain_root` relative to `base`, the base
/// snapshot manifest from [`crate::state::OriginState::files`].
///
/// The domain's generated-index policy is read from its own `MANIFEST.md`
/// rather than passed in, and that is the point: a repository is shared by
/// people who must not disagree about what a share contains, so no caller gets
/// to choose. A domain that declares nothing keeps its indexes local.
///
/// Walk rules, mirroring `crystalline_index::sync`'s conventions:
///
/// - dot-files and dot-directories are skipped at any depth; the domain root
///   itself is never pruned, even if its own name starts with a dot.
/// - `log.md` is skipped at any depth: an append-only activity log is written
///   rather than derived, and sharing one would collide on every line.
///   `index.md` is skipped too unless the domain declares
///   [`GeneratedIndexes::Shared`], and when it is skipped it is skipped on
///   BOTH sides, the walk and the base snapshot (see
///   `participates_in_change_detection`, which says why that is not
///   optional).
/// - every non-hidden file is included regardless of extension.
/// - a file larger than [`MAX_SHARED_FILE_BYTES`] is reported in
///   `skipped_large` instead of being hashed or classified as a change.
/// - a file with no base entry is [`LocalChange::Added`].
/// - a file with a base entry is hashed and compared against the recorded
///   size and digest; content that still matches (a file touched or rewritten
///   with identical bytes, whatever its new mtime) is not a change at all,
///   and anything else is [`LocalChange::Modified`].
/// - a base entry for a path that takes part in detection and has no file on
///   disk is [`LocalChange::Deleted`]; a base entry for a path that does not
///   take part is nothing at all, whether or not the file is there, unless
///   another base entry differing from it only in case IS on disk, in which
///   case nothing is reported: the two cannot be told apart on a
///   case-insensitive filesystem, and offering to delete one of them is
///   offering to delete the file the user can see.
/// - a file whose path differs from exactly one base entry by case alone is
///   that entry, not an addition plus a deletion. The case-folding pass in the
///   body states the exact conditions, and why a case-sensitive filesystem is
///   handled by those conditions rather than by probing for one.
///
/// Relative paths are always forward-slash normalized, regardless of
/// platform, and the returned changes are sorted by path: directory walk
/// order differs per filesystem, and everything downstream - proposal
/// bodies, outcome listings, previews - reads better and tests stably when
/// the order is the paths' own.
pub fn detect_local_changes(
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
) -> Result<LocalChanges, RemoteError> {
    detect_local_changes_with(
        domain_root,
        base,
        crystalline_core::generated_indexes_at(domain_root),
        ReflectionMode::declared(crystalline_core::reflection_at(domain_root)),
        None,
        None,
    )
}

/// [`detect_local_changes`], with the origin state directory whose base
/// snapshot copies say what a stamp's bytes were.
///
/// Crystalline writes a markdown file as LF while the base snapshot keeps the
/// origin's own bytes, so a file the origin holds as CRLF differs from its
/// stamp the moment it lands, with nothing changed but its line endings. Such
/// a file is not a local change: when a `.md` file's sha differs from its
/// stamp, the base copy is read, and when that copy is what the stamp
/// describes and both read the same as LF, the file counts as unchanged. The
/// extra read is paid only on a mismatch.
///
/// `reflection` is the Reflection mode in effect, handed in by the caller and
/// never read from the MANIFEST here: a pending switch arrives as `Off`, so
/// the engrams still under `reflections/` keep being shared.
pub fn detect_local_changes_against(
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
    state_dir: &Path,
    reflection: ReflectionMode,
) -> Result<LocalChanges, RemoteError> {
    detect_local_changes_by(domain_root, base, state_dir, reflection, Digests::Exact)
}

/// [`detect_local_changes_against`], with the caller saying whether every file
/// is read (see [`Digests`]). The memory is the one of the
/// [`WalkContext`] this runs in.
pub fn detect_local_changes_by(
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
    state_dir: &Path,
    reflection: ReflectionMode,
    digests: Digests,
) -> Result<LocalChanges, RemoteError> {
    // The LF digests recorded beside the stamps, read once for the whole walk.
    // A digest describes the stamp recorded next to it, so it is trusted only
    // for a path whose stamp in `base` is that very stamp: a caller passing a
    // tip that differs from the recorded base gets the base-copy fallback.
    let lf_digests: Option<BTreeMap<String, String>> = crate::state::OriginState::load(state_dir)
        .ok()
        .flatten()
        .map(|state| {
            state
                .lf_digests
                .into_iter()
                .filter(|(rel, _)| {
                    base.get(rel)
                        .is_some_and(|b| state.files.get(rel) == Some(b))
                })
                .collect()
        });
    walk_tree(
        domain_root,
        base,
        crystalline_core::generated_indexes_at(domain_root),
        reflection,
        Some(state_dir),
        lf_digests.as_ref(),
        digests,
    )
}

/// [`detect_local_changes_by`] for async code: on the blocking pool, under
/// the [`crate::walk::WalkContext`] the caller runs in.
pub(crate) async fn local_changes_off_runtime(
    domain_root: &Path,
    base: BTreeMap<String, BaseStamp>,
    state_dir: &Path,
    reflection: ReflectionMode,
    digests: Digests,
) -> Result<LocalChanges, RemoteError> {
    let (root, state_dir) = (domain_root.to_path_buf(), state_dir.to_path_buf());
    crate::walk::off_runtime(move || {
        detect_local_changes_by(&root, &base, &state_dir, reflection, digests)
    })
    .await?
}

/// The same with no base copies to compare against, for a caller that asks
/// where the files of `base` lie on this disk rather than what to share.
pub(crate) async fn plain_changes_off_runtime(
    domain_root: &Path,
    base: BTreeMap<String, BaseStamp>,
    reflection: ReflectionMode,
    digests: Digests,
) -> Result<LocalChanges, RemoteError> {
    let root = domain_root.to_path_buf();
    crate::walk::off_runtime(move || {
        walk_tree(
            &root,
            &base,
            crystalline_core::generated_indexes_at(&root),
            reflection,
            None,
            None,
            digests,
        )
    })
    .await?
}

/// What a walked file looks like now. On Windows the walk only knows what the
/// folder's listing says, which can be behind the file, so the file itself is
/// asked there. That opens each file, which is slow on a large tree, so the
/// calls of one batch run side by side ([`stats_of`]).
fn metadata_now(entry: &DirEntry) -> std::io::Result<std::fs::Metadata> {
    #[cfg(test)]
    walk_log::stat(entry.path());
    #[cfg(windows)]
    let meta = std::fs::symlink_metadata(entry.path());
    #[cfg(not(windows))]
    let meta = entry.metadata().map_err(walk_io_error);
    meta
}

/// How a walk asks its files for their stat: so many files at a time, on so
/// many threads. For a tree at rest it changes only how long the walk takes.
///
/// The files of a batch are read after all of them were asked, so a larger
/// batch means an older stat at the read, and a file deleted in between ends
/// the walk with an error. That is why the batch is no larger than threads
/// need, and one file where there are no threads.
#[derive(Debug, Clone, Copy)]
struct StatPlan {
    batch: usize,
    threads: usize,
}

impl StatPlan {
    /// The fewest files that are worth starting threads for.
    const WORTH_THREADS: usize = 256;

    /// The plan for this machine. Only Windows gets batches and threads:
    /// elsewhere a stat opens no file.
    fn here() -> StatPlan {
        StatPlan::for_cores(if cfg!(windows) {
            std::thread::available_parallelism().map_or(1, |cores| cores.get())
        } else {
            1
        })
    }

    /// The plan for so many cores: a batch only where there are threads to
    /// share it.
    fn for_cores(cores: usize) -> StatPlan {
        let threads = cores.min(4);
        let batch = if threads > 1 {
            StatPlan::WORTH_THREADS
        } else {
            1
        };
        StatPlan { batch, threads }
    }
}

/// What asking for stats cost one walk, for its log line.
#[derive(Default)]
struct StatTally {
    files: usize,
    took: Duration,
}

/// What each of `entries` looks like now ([`metadata_now`]), in their order.
fn stats_of(entries: &[DirEntry], plan: StatPlan) -> Vec<std::io::Result<std::fs::Metadata>> {
    if plan.threads <= 1 || entries.len() < StatPlan::WORTH_THREADS {
        return entries.iter().map(metadata_now).collect();
    }
    let part = entries.len().div_ceil(plan.threads);
    let mut stats: Vec<Option<std::io::Result<std::fs::Metadata>>> = Vec::new();
    stats.resize_with(entries.len(), || None);
    std::thread::scope(|scope| {
        for (entries, stats) in entries.chunks(part).zip(stats.chunks_mut(part)) {
            // A thread the system refuses to start leaves its part to the
            // line below the scope.
            let _ = std::thread::Builder::new().spawn_scoped(scope, move || {
                for (entry, stat) in entries.iter().zip(stats) {
                    *stat = Some(metadata_now(entry));
                }
            });
        }
    });
    let stats = stats.into_iter().zip(entries);
    stats
        .map(|(stat, entry)| stat.unwrap_or_else(|| metadata_now(entry)))
        .collect()
}

fn read_walked(path: &Path, rel: &str) -> Result<Vec<u8>, RemoteError> {
    #[cfg(any(test, feature = "testing"))]
    walk_log::read(path);
    std::fs::read(path).map_err(|e| RemoteError::working_tree(rel.to_string(), e))
}

/// The digest of a walked file, and its bytes when it had to be read for it.
/// `meta` was taken before the read, so a file that changes between the two is
/// remembered under its older stat and read again next time.
fn digest_of(
    path: &Path,
    rel: &str,
    meta: &std::fs::Metadata,
    mut recall: Option<&mut Recall>,
) -> Result<(String, Option<Vec<u8>>), RemoteError> {
    let stat = StatKey::of(meta);
    if let Some(sha256) = recall.as_deref_mut().and_then(|r| r.digest(rel, &stat)) {
        return Ok((sha256, None));
    }
    let bytes = read_walked(path, rel)?;
    let sha256 = sha256_hex(&bytes);
    if let Some(recall) = recall {
        recall.learn(rel, stat, &sha256);
    }
    Ok((sha256, Some(bytes)))
}

fn same_text_as_base(state_dir: Option<&Path>, rel: &str, stamp: &BaseStamp, disk: &[u8]) -> bool {
    state_dir.is_some_and(|dir| matches_base_as_lf(dir, rel, stamp, disk))
}

/// Whether a file of `size` bytes and digest `sha` is the base entry `stamp`
/// describes: the same bytes, or (for a CRLF origin file) the same text as LF,
/// which `lf` carries as the digest of the base copy's LF form.
pub(crate) fn same_as_base(stamp: &BaseStamp, lf: Option<&str>, size: u64, sha: &str) -> bool {
    (stamp.size == size && stamp.sha256 == sha) || lf == Some(sha)
}

/// Whether `disk`, a markdown file whose bytes differ from `stamp`, is the
/// base copy under `state_dir` apart from its line endings: the copy is what
/// the stamp describes, and both read the same as LF.
pub fn matches_base_as_lf(state_dir: &Path, rel: &str, stamp: &BaseStamp, disk: &[u8]) -> bool {
    let is_markdown = Path::new(rel)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    if !is_markdown {
        return false;
    }
    let Ok(Some(copy)) = crate::state::read_base_file(state_dir, rel) else {
        return false;
    };
    if sha256_hex(&copy) != stamp.sha256 {
        return false;
    }
    match (std::str::from_utf8(disk), std::str::from_utf8(&copy)) {
        (Ok(disk), Ok(copy)) => crystalline_core::to_lf(disk) == crystalline_core::to_lf(copy),
        _ => false,
    }
}

/// Test seam: one record per working tree walk, so a test can assert where and
/// how often a tree is read rather than infer it from timing.
#[cfg(any(test, feature = "testing"))]
pub mod walk_log {
    use std::path::{Path, PathBuf};
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::thread::ThreadId;
    use std::time::Duration;

    /// One walk of a domain root.
    #[derive(Debug, Clone)]
    pub struct Walk {
        /// The domain root that was walked.
        pub root: PathBuf,
        /// The thread the walk ran on.
        pub thread: ThreadId,
    }

    static WALKS: Mutex<Vec<Walk>> = Mutex::new(Vec::new());
    static HELD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    static READS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    static RELEASED: Condvar = Condvar::new();

    /// The longest a held walk waits, so a test that fails never hangs.
    const HOLD_LIMIT: Duration = Duration::from_secs(20);

    /// Walks of `root` wait where they start until this is dropped: a tree
    /// that takes as long to read as the test needs it to.
    pub struct Hold(PathBuf);

    impl Drop for Hold {
        fn drop(&mut self) {
            HELD.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|held| *held != self.0);
            RELEASED.notify_all();
        }
    }

    /// Holds every walk of `root` that starts from now on.
    pub fn hold(root: &Path) -> Hold {
        HELD.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(root.to_path_buf());
        Hold(root.to_path_buf())
    }

    pub(super) fn record(root: &Path) {
        WALKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Walk {
                root: root.to_path_buf(),
                thread: std::thread::current().id(),
            });
        let held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        drop(RELEASED.wait_timeout_while(held, HOLD_LIMIT, |held| held.iter().any(|h| h == root)));
    }

    pub(super) fn read(path: &Path) {
        READS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(path.to_path_buf());
        #[cfg(test)]
        run_on_read(path);
    }

    #[cfg(test)]
    type OnRead = (PathBuf, Box<dyn FnOnce() + Send>);
    #[cfg(test)]
    static ON_READ: Mutex<Vec<OnRead>> = Mutex::new(Vec::new());

    /// Runs `action` once, right before a walk reads the file `path`: what
    /// somebody else does to the tree while it is walked.
    #[cfg(test)]
    pub(super) fn on_read(path: &Path, action: impl FnOnce() + Send + 'static) {
        ON_READ
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((path.to_path_buf(), Box::new(action)));
    }

    #[cfg(test)]
    fn run_on_read(path: &Path) {
        let mut waiting = ON_READ.lock().unwrap_or_else(PoisonError::into_inner);
        let found = waiting.iter().position(|(of, _)| of == path);
        let action = found.map(|at| waiting.swap_remove(at).1);
        drop(waiting);
        if let Some(action) = action {
            action();
        }
    }

    #[cfg(test)]
    static STATS: Mutex<Vec<(PathBuf, ThreadId)>> = Mutex::new(Vec::new());

    #[cfg(test)]
    pub(super) fn stat(path: &Path) {
        STATS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((path.to_path_buf(), std::thread::current().id()));
    }

    /// The threads that asked files under `root` for their stat so far, one
    /// entry per file, removed from the log.
    #[cfg(test)]
    pub(super) fn take_stat_threads(root: &Path) -> Vec<ThreadId> {
        let mut stats = STATS.lock().unwrap_or_else(PoisonError::into_inner);
        let (taken, kept): (Vec<_>, Vec<_>) = stats
            .drain(..)
            .partition(|(path, _)| path.starts_with(root));
        *stats = kept;
        taken.into_iter().map(|(_, thread)| thread).collect()
    }

    /// The files under `root` that walks have read the bytes of so far,
    /// relative and sorted, removed from the log.
    pub fn take_reads(root: &Path) -> Vec<String> {
        let mut taken = take_reads_in_order(root);
        taken.sort();
        taken
    }

    /// The same in the order they were read.
    pub(super) fn take_reads_in_order(root: &Path) -> Vec<String> {
        let mut reads = READS.lock().unwrap_or_else(PoisonError::into_inner);
        let (taken, kept): (Vec<_>, Vec<_>) =
            reads.drain(..).partition(|path| path.starts_with(root));
        *reads = kept;
        taken
            .iter()
            .filter_map(|path| path.strip_prefix(root).ok())
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    /// How many walks of `root` are in the log.
    pub fn peek(root: &Path) -> usize {
        WALKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|walk| walk.root == root)
            .count()
    }

    /// The walks of `root` recorded so far, removed from the log. Keyed by
    /// root so tests running side by side do not see each other's.
    pub fn take(root: &Path) -> Vec<Walk> {
        let mut walks = WALKS.lock().unwrap_or_else(PoisonError::into_inner);
        let (taken, kept) = walks.drain(..).partition(|walk| walk.root == root);
        *walks = kept;
        taken
    }
}

/// [`detect_local_changes`] with the domain's generated-index policy and
/// Reflection mode supplied rather than read: the pure half, whose only IO is reading the files it
/// walks. Crate-internal on purpose: a caller outside would be a caller
/// choosing what a share contains, which is the domain's choice and not
/// theirs.
pub(crate) fn detect_local_changes_with(
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
    indexes: GeneratedIndexes,
    reflection: ReflectionMode,
    base_copies: Option<&Path>,
    lf_digests: Option<&BTreeMap<String, String>>,
) -> Result<LocalChanges, RemoteError> {
    walk_tree(
        domain_root,
        base,
        indexes,
        reflection,
        base_copies,
        lf_digests,
        Digests::Exact,
    )
}

/// The one walk behind every function above. What it reads goes into the
/// memory of this tree, where the current context has one, also when the walk
/// then fails: a tree that always fails is not read from the start each time.
fn walk_tree(
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
    indexes: GeneratedIndexes,
    reflection: ReflectionMode,
    base_copies: Option<&Path>,
    lf_digests: Option<&BTreeMap<String, String>>,
    digests: Digests,
) -> Result<LocalChanges, RemoteError> {
    #[cfg(any(test, feature = "testing"))]
    walk_log::record(domain_root);
    let started = Instant::now();
    let mut tally = StatTally::default();
    let memory = WalkContext::memory_of(domain_root);
    let mut recall = memory
        .as_deref()
        .map(|memory| Recall::begin(memory, digests));
    let found = compare_tree(
        domain_root,
        base,
        indexes,
        reflection,
        base_copies,
        lf_digests,
        recall.as_mut(),
        StatPlan::here(),
        &mut tally,
    );
    if let Some(recall) = recall {
        recall.finish(found.is_ok());
    }
    tracing::debug!(
        "walk of {}: {} files, stats in {} ms, all in {} ms",
        domain_root.display(),
        tally.files,
        tally.took.as_millis(),
        started.elapsed().as_millis()
    );
    found
}

/// The files are asked for their stat in batches and then compared one after
/// the other, in the order the walk came across them. So the first failure in
/// that order is the one returned, and every file before it is remembered.
#[allow(clippy::too_many_arguments)]
fn compare_tree(
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
    indexes: GeneratedIndexes,
    reflection: ReflectionMode,
    base_copies: Option<&Path>,
    lf_digests: Option<&BTreeMap<String, String>>,
    mut recall: Option<&mut Recall>,
    plan: StatPlan,
    tally: &mut StatTally,
) -> Result<LocalChanges, RemoteError> {
    // What each path of the domain is. Every class takes part in a share
    // today; a class that never travels with the engrams says so here, on the
    // base and on the walk alike, so it never turns into a proposed deletion.
    // With a Reflection in effect nothing under `reflections/` is this
    // share's business in either direction: the Reflection has its own home
    // and its own backup branch, and a base that recorded files there must
    // not turn them into proposed deletions, which is why the base is
    // narrowed by the same test as the walk.
    let layout = DomainLayout::bare(reflection);
    let mut changes = Vec::new();
    let mut skipped_large = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    // Walked files with no byte-exact base entry. Held back until the walk is
    // over so the case-folding pass below can weigh every disk path at once
    // rather than guess from whatever walk order the filesystem happened to
    // hand us. The hash is `Some` for a file that was read, `None` for one
    // skipped as too large: such a file reports no change either way, but it
    // still has to be able to claim its base entry so that entry is not
    // reported deleted.
    let mut unmatched: Vec<(String, u64, Option<String>)> = Vec::new();

    // The base snapshot, narrowed to the paths that take part in change
    // detection, and narrowed HERE so every comparison below inherits it: the
    // exact-match lookup in the walk, the case-folding pass, and above all the
    // subtraction at the end that turns an unseen base key into a deletion.
    //
    // This is the other half of the symmetry
    // [`participates_in_change_detection`] describes, and it is the half that
    // is easy to leave out, because filtering the walk alone looks like it
    // already did the job. It does not: the walk stops seeing the file and the
    // subtraction keeps expecting it, so every generated index a repository
    // pulled before the switch existed turns into a proposed deletion of a
    // file that is right there on disk, on every share, forever. Shadowing the
    // parameter is deliberate - there is no unfiltered map left in scope to
    // reach for by accident.
    let base: BTreeMap<&str, &BaseStamp> = base
        .iter()
        .filter(|(rel, _)| {
            participates_in_change_detection(rel, indexes) && layout.classify(rel).shares()
        })
        .map(|(rel, stamp)| (rel.as_str(), stamp))
        .collect();

    // Files that wait for their stat, in walk order, and what is done with them
    // once they have it.
    let mut pending: Vec<(DirEntry, String)> = Vec::new();
    let mut flush = |pending: &mut Vec<(DirEntry, String)>, mut recall: Option<&mut Recall>| {
        let (entries, rels): (Vec<_>, Vec<_>) = pending.drain(..).unzip();
        let asked = Instant::now();
        let stats = stats_of(&entries, plan);
        tally.took += asked.elapsed();
        tally.files += entries.len();
        for ((entry, rel), meta) in entries.iter().zip(rels).zip(stats) {
            let meta = meta.map_err(|e| RemoteError::working_tree(rel.clone(), e))?;
            seen.insert(rel.clone());

            let mut size = meta.len();
            let mut read = None;
            if size <= MAX_SHARED_FILE_BYTES {
                let (sha256, bytes) = digest_of(entry.path(), &rel, &meta, recall.as_deref_mut())?;
                // The stat may be behind the bytes, and the digest is theirs.
                if let Some(bytes) = &bytes {
                    size = bytes.len() as u64;
                }
                read = Some((sha256, bytes));
            }
            let Some((sha256, bytes)) = read.filter(|_| size <= MAX_SHARED_FILE_BYTES) else {
                if !base.contains_key(rel.as_str()) {
                    unmatched.push((rel.clone(), size, None));
                }
                skipped_large.push((rel, size));
                continue;
            };

            match base.get(rel.as_str()) {
                Some(stamp) => {
                    let lf = lf_digests.and_then(|m| m.get(&rel)).map(String::as_str);
                    // A path the map covers is decided by its digest. For one it does
                    // not cover the base copy decides: every file that is LF
                    // already (`state::lf_digest`), and a state from 0.22.0.
                    let covered = lf.is_some();
                    let mut same = same_as_base(stamp, lf, size, &sha256);
                    if !same && !covered {
                        let bytes = match bytes {
                            Some(bytes) => bytes,
                            None => read_walked(entry.path(), &rel)?,
                        };
                        same = same_text_as_base(base_copies, &rel, stamp, &bytes);
                    }
                    if !same {
                        changes.push(LocalChange::Modified { path: rel, sha256 });
                    }
                }
                None => unmatched.push((rel, size, Some(sha256))),
            }
        }
        Ok::<(), RemoteError>(())
    };

    for entry in WalkDir::new(domain_root)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !is_hidden(e.file_name().to_string_lossy().as_ref()))
    {
        // A walk error is never read as "the file is gone": the walk stops and
        // names what it could not list, so nothing it did not see can reach a
        // share as a deletion.
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                flush(&mut pending, recall)?;
                let at = err
                    .path()
                    .map(|p| rel_path(domain_root, p))
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| ".".to_string());
                return Err(RemoteError::working_tree(at, walk_io_error(err)));
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = rel_path(domain_root, entry.path());
        if let Some(recall) = recall.as_deref_mut() {
            recall.on_disk(&rel);
        }
        if !(participates_in_change_detection(&rel, indexes) && layout.classify(&rel).shares()) {
            continue;
        }

        pending.push((entry, rel));
        if pending.len() == plan.batch {
            flush(&mut pending, recall.as_deref_mut())?;
        }
    }
    flush(&mut pending, recall)?;

    // Case-only path differences are the same file, not an addition plus a
    // deletion.
    //
    // Why this exists: git can hold `Classes/Common/a.md` and
    // `classes/common/a.md` at once; macOS APFS and Windows NTFS cannot. So a
    // team repository that once carried both spellings, then collapsed them
    // into one with a rename, leaves a member's base snapshot holding the old
    // spelling while the walk yields the new one. Comparing the two as byte
    // strings reported that file both `Added` under the new name and `Deleted`
    // under the old one, and the deletion was shareable: one click from
    // proposing that the team repository delete a file that exists.
    //
    // The fold is applied only where it is unambiguous. A walked path with no
    // exact base entry adopts a base entry when all three hold:
    //
    //   1. exactly one base key folds to the same value, so there is no
    //      question which entry is meant,
    //   2. that base key was not itself found on disk, so nothing is being
    //      taken away from a file that matched exactly, and
    //   3. exactly one unmatched walked path folds to that value, so two disk
    //      files are never both claiming one base entry.
    //
    // Fail any of them and nothing is folded. Fail 2 or 3 and the walked path
    // is `Added` beside the base key's own fate. Fail 1 (the base holds two or
    // more spellings) with none of them on disk exactly, and the plan stops
    // and names the spellings (see the deletion pass below). Those are
    // genuinely ambiguous trees, and there guessing is worse than reporting -
    // a repository holding both spellings is what verify rule `E009` exists
    // to flag.
    //
    // Case-sensitive filesystems: this deliberately does NOT probe the
    // filesystem, and relies on the guard above alone. Four reasons.
    //
    //   - The guard already covers the case that matters: two files differing
    //     only in case coexisting on ext4 or a case-sensitive APFS volume.
    //     That is two situations, and each is safe for its own reason. If the
    //     base records both spellings, both files match byte-exactly, neither
    //     is unmatched and this pass is never reached at all. If the base
    //     records only one, the other file is unmatched and does reach the
    //     pass - and condition 2 rejects it, because the base key it would
    //     fold onto is sitting in `seen`, matched by the file beside it.
    //   - A probe would answer the wrong question. The base snapshot may have
    //     been written on another machine and another filesystem than the one
    //     walking now - pulled by Linux CI, `status` run on a mac - so the
    //     local filesystem's case sensitivity says nothing about where the
    //     recorded spellings came from.
    //   - One probe could not even answer for one domain. A domain root can
    //     span mount points of differing case sensitivity, so a probe at the
    //     root would be wrong for the paths below the other mount.
    //   - It would add an IO failure mode to a function whose only IO today is
    //     reading files it is already walking.
    //
    // What it costs, on every platform: a deliberate case-only rename (the old
    // spelling gone, the new one present, both otherwise unique) is read as
    // the file it already was, so it is not shared. That is a real capability
    // given up. A case-only rename is perfectly representable everywhere -
    // it leaves one path, and APFS and NTFS are both case-preserving - so
    // nothing about the filesystems excuses the loss.
    //
    // It is given up because this function cannot tell the two apart. A
    // deliberate rename and a spelling collapsed upstream and then pulled
    // present identically: the base holds one spelling, the disk holds the
    // other, the content is the same. No local evidence separates them. So the
    // asymmetry of being wrong decides it. Read it as a rename and the
    // upstream case is a proposal to delete a teammate's file; read it as the
    // same file and the deliberate case is one rename that has to be made
    // again. A missed change costs a later sync, a phantom deletion costs
    // somebody their work.
    let mut folded_base: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for key in base.keys() {
        folded_base.entry(fold_case(key)).or_default().push(key);
    }
    let mut folded_disk: BTreeMap<String, usize> = BTreeMap::new();
    for (rel, _, _) in &unmatched {
        *folded_disk.entry(fold_case(rel)).or_default() += 1;
    }

    let mut adopted: BTreeSet<&str> = BTreeSet::new();
    let mut disk_paths: BTreeMap<String, String> = BTreeMap::new();
    for (rel, size, sha256) in &unmatched {
        let folded = fold_case(rel);
        let claim = folded_base
            .get(&folded)
            .filter(|keys| keys.len() == 1)
            .filter(|_| folded_disk.get(&folded) == Some(&1))
            .map(|keys| keys[0])
            .filter(|key| !seen.contains(*key));

        if let Some(key) = claim {
            adopted.insert(key);
            disk_paths.insert(key.to_string(), rel.clone());
        }

        match (claim, sha256) {
            (Some(key), Some(sha256)) => {
                // The base's spelling, not the disk's: what travels upstream
                // has to be the name the repository already knows. That name
                // is, by construction, one the walk never saw - adoption
                // requires it not be in `seen` - so on a case-sensitive
                // filesystem it opens nothing, and this branch is reachable
                // there: a Linux user who re-cases a directory and then edits
                // a file inside it lands exactly here. `disk_paths` carries
                // the spelling that does open, so the share reads the file
                // that exists while the proposal writes the name the
                // repository knows.
                let stamp = base[key];
                let lf = lf_digests.and_then(|m| m.get(key)).map(String::as_str);
                let unchanged = same_as_base(stamp, lf, *size, sha256)
                    || (lf.is_none()
                        && base_copies.is_some()
                        && disk_paths
                            .get(key)
                            .and_then(|disk| read_walked(&domain_root.join(disk), disk).ok())
                            .is_some_and(|bytes| {
                                same_text_as_base(base_copies, key, stamp, &bytes)
                            }));
                if !unchanged {
                    changes.push(LocalChange::Modified {
                        path: key.to_string(),
                        sha256: sha256.clone(),
                    });
                }
            }
            // Refused rather than guessed: the file is too large to read, so
            // nothing can show that the base spelling and this one are the
            // same file, and the share would carry the base spelling's fate.
            (Some(key), None) => {
                return Err(RemoteError::Refused(format!(
                    "'{rel}' is too large to share and differs only in letter case from '{key}' in the last shared state. Rename it to match, then share again."
                )));
            }
            (None, Some(sha256)) => changes.push(LocalChange::Added {
                path: rel.clone(),
                sha256: sha256.clone(),
            }),
            (None, None) => {}
        }
    }

    // A base entry with no file on disk is a deletion - unless another base
    // entry that differs from it only in case IS on disk.
    //
    // That is the ambiguity the fold above declines to resolve, seen from the
    // other side. The base holds `Common/X.md` and `common/X.md`; a macOS or
    // Windows checkout can hold only one of them, so one matches byte-exactly
    // and the other looks gone. It is not gone, it was never checked out, and
    // on that machine there is no evidence at all that would tell those two
    // apart - `E009` reports the pair, but only where the pair can exist, so
    // never on the platform that suffers from it, and a verify finding does
    // not gate a share in any case.
    //
    // So the same asymmetry that governs the fold governs this: reporting the
    // deletion offers to remove a file the user can see, one click from
    // proposing that a teammate's work be deleted, while suppressing it on a
    // case-sensitive filesystem loses a real deletion, which costs one later
    // sync once the pair is renamed apart. This does not touch the fold and
    // guesses at nothing: it declines to claim a file is gone when a file that
    // is indistinguishable from it on this machine is right there.
    let removed_but_for_case: BTreeSet<&str> = folded_base
        .values()
        .filter(|keys| keys.len() > 1 && keys.iter().any(|k| seen.contains(*k)))
        .flat_map(|keys| keys.iter().copied())
        .collect();

    let seen_folded: BTreeSet<String> = seen.iter().map(|p| fold_case(p)).collect();
    for rel in base.keys() {
        if !seen.contains(*rel) && !adopted.contains(rel) && !removed_but_for_case.contains(rel) {
            // The walk did not see it. That is a deletion only when the
            // operating system says the path is not there. Any other answer
            // (the file answers, or the question fails) means the walk could
            // not see it for another reason, and the plan stops with the file
            // named instead of proposing to delete it.
            //
            // The base holds two or more spellings of this path that differ
            // only in letter case, none of them is on disk exactly, and the
            // walk saw a file under yet another spelling. A case-insensitive
            // filesystem answers "a file is there" for every spelling, so
            // nothing here can tell which one the file stands for or whether
            // the others were deleted. A deletion would ask the team
            // repository to drop a teammate's file, so the plan stops and
            // names the spellings instead. This is decided before the
            // filesystem is asked, so every platform gives the same answer.
            let folded = fold_case(rel);
            if seen_folded.contains(&folded)
                && let Some(keys) = folded_base.get(&folded)
                && keys.len() > 1
            {
                let named = keys
                    .iter()
                    .map(|k| format!("'{k}'"))
                    .collect::<Vec<_>>()
                    .join(" and ");
                return Err(RemoteError::Refused(format!(
                    "{named} in the team repository differ only in letter case. Windows and macOS can hold only one of them, so Crystalline cannot tell whether one was deleted. In the team repository, give each of these files a new name that differs in more than letter case. Do this from a computer that can hold all of them, then try again."
                )));
            }
            match std::fs::symlink_metadata(domain_root.join(rel)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(RemoteError::working_tree(*rel, e)),
                Ok(_) => {
                    return Err(RemoteError::Refused(format!(
                        "'{rel}' is in the last shared state and still on disk, but Crystalline could not see it as a file. It may be behind a link or a redirected folder. Replace the link with a real folder that holds the same files, then try again."
                    )));
                }
            }
            changes.push(LocalChange::Deleted {
                path: (*rel).to_string(),
            });
        }
    }

    changes.sort_by(|a, b| a.path().cmp(b.path()));

    Ok(LocalChanges {
        changes,
        skipped_large,
        disk_paths,
    })
}

/// Pairs an `Added` change with a `Deleted` change of identical content hash:
/// the same bytes showing up under a new path and vanishing from an old one
/// almost always means the file was renamed or moved rather than genuinely
/// replaced. Returned as `(deleted_path, added_path)`. For nicer summaries
/// only: nothing downstream depends on the pairing being complete or correct,
/// it never changes what gets shared.
///
/// Matches added hashes against the base snapshot's recorded hash for each
/// deleted path, so it needs no re-reading of file content: `detect_local_changes`
/// already carries the hash on every `Added` change, and `base` already
/// carries the hash for every path that could be `Deleted`.
pub fn pair_renames(
    changes: &LocalChanges,
    base: &BTreeMap<String, BaseStamp>,
) -> Vec<(String, String)> {
    pair_renames_with(changes, base, &BTreeMap::new())
}

/// [`pair_renames`], also indexing each deleted path by its LF digest (the
/// origin state's `lf_digests`), so the rename of a CRLF origin file, which
/// Crystalline wrote as LF, pairs with its `Added` LF hash.
pub fn pair_renames_with(
    changes: &LocalChanges,
    base: &BTreeMap<String, BaseStamp>,
    lf_digests: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut deleted_by_hash: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for change in &changes.changes {
        if let LocalChange::Deleted { path } = change
            && let Some(stamp) = base.get(path)
        {
            deleted_by_hash
                .entry(stamp.sha256.as_str())
                .or_default()
                .push(path.as_str());
            if let Some(lf) = lf_digests.get(path) {
                deleted_by_hash
                    .entry(lf.as_str())
                    .or_default()
                    .push(path.as_str());
            }
        }
    }

    let mut used: BTreeSet<&str> = BTreeSet::new();
    let mut pairs = Vec::new();
    for change in &changes.changes {
        if let LocalChange::Added { path, sha256 } = change
            && let Some(candidates) = deleted_by_hash.get(sha256.as_str())
            && let Some(from) = candidates.iter().find(|c| !used.contains(*c))
        {
            used.insert(from);
            pairs.push((from.to_string(), path.clone()));
        }
    }
    pairs
}

/// The per-domain config file name. Starts with a dot like every other
/// dot-file, but it is a real, meaningful part of the domain (verify
/// overrides, required files) rather than tooling clutter, so it travels
/// with the domain like any other tracked file instead of being filtered out
/// as hidden.
const DOMAIN_CONFIG_FILE_NAME: &str = ".crystalline.yaml";

/// True for any name starting with `.`, except the special `.` and `..`
/// directory entries and [`DOMAIN_CONFIG_FILE_NAME`].
fn is_hidden(name: &str) -> bool {
    name.starts_with('.') && name != "." && name != ".." && name != DOMAIN_CONFIG_FILE_NAME
}

/// The single hidden-path rule every ingestion boundary in this crate must
/// apply, so [`crate::state::OriginState::files`] only ever contains paths
/// [`detect_local_changes`] can also see: without this, a hidden file stamped
/// into the base snapshot by one path but skipped by the working-tree walk
/// looks like a local deletion in `status`, and worse, like something to
/// delete upstream in a share proposal.
///
/// True when `rel_path` (a forward-slash relative path, domain-rooted) is, or
/// sits under, a hidden directory or file: any `/`-separated component for
/// which [`is_hidden`] is true. This mirrors the walk [`detect_local_changes`]
/// performs component by component, so a component that is itself
/// [`DOMAIN_CONFIG_FILE_NAME`] never makes the whole path hidden on its own,
/// but a hidden ancestor directory still does even when the leaf name is
/// `.crystalline.yaml` (the walk would have pruned that directory before ever
/// reaching the file, so this function must agree).
///
/// Used by [`crate::archive::extract_tarball`] (skipping hidden entries
/// before they are written or stamped into a base snapshot) and
/// [`crate::ops`]'s compare-path filter (dropping hidden upstream changes
/// before a blob is ever fetched for one).
pub(crate) fn is_hidden_path(rel_path: &str) -> bool {
    rel_path.split('/').any(is_hidden)
}

/// The fixed "never travels with a domain, whatever it declares" rule: a
/// hidden path, or the OKF reserved log file (`log.md`).
///
/// The two reserved names part company here. `log.md` is an append-only
/// activity log, written rather than derived, and two members appending to
/// their own copies would collide on every line, so it never travels, and no
/// declaration can make it. `index.md` is generated from the files it lists,
/// so both answers are defensible and the domain chooses between them in its
/// MANIFEST: see [`participates_in_change_detection`] for the switch and
/// [`crystalline_core::GeneratedIndexes`] for the trade.
///
/// This fixed rule is what every INGESTION boundary applies -
/// [`crate::archive::extract_tarball`] and [`crate::ops`]'s compare-path
/// filter - and it deliberately does not consult the switch. A pull records
/// the origin's copy of an index in the base snapshot either way, and never
/// writes it over the local file (see [`crate::ops::pull`]): with the switch
/// at `shared` that is what lets the next share carry the locally generated
/// listing upstream, and with it at `local` the recorded entry is simply
/// inert, because detection skips that key on both sides. The two ingestion
/// paths also have to agree with each other about what belongs to a domain,
/// and a tarball extraction has no MANIFEST to consult yet in any case.
pub(crate) fn is_excluded_path(rel_path: &str) -> bool {
    is_hidden_path(rel_path)
        || (crystalline_core::is_reserved_path(rel_path)
            && !crystalline_core::is_index_path(rel_path))
}

/// **The one rule deciding whether a path takes part in change detection at
/// all**, for a domain whose generated-index policy is `indexes`. A path this
/// rejects is never an addition, never a modification and never a deletion: it
/// is not this domain's business, in either direction.
///
/// [`is_excluded_path`] is the fixed half of it - hidden paths and the
/// activity log, which never travel whatever a domain declares. The switchable
/// half is the generated directory index: it takes part only when the domain
/// declares [`GeneratedIndexes::Shared`].
///
/// **Both the walk and the base snapshot must go through this, and a reader
/// who is about to apply it to only one of them should stop.** Deletions are
/// derived by subtraction: every base-snapshot key the walk did not see is
/// reported [`LocalChange::Deleted`]. Filter the walk alone and every index
/// already recorded in a base snapshot - which is every index in every
/// repository that pulled one before the switch existed - becomes a proposed
/// deletion, on the first share and on every share after it, forever. That is
/// the phantom-deletion class: a share one click away from removing files
/// upstream that are sitting right there on disk. The symmetry is what makes
/// an upgraded repository quiet instead: the walk skips the index, the base
/// comparison skips the same key, and nothing is proposed either way.
pub(crate) fn participates_in_change_detection(rel_path: &str, indexes: GeneratedIndexes) -> bool {
    if is_excluded_path(rel_path) {
        return false;
    }
    indexes == GeneratedIndexes::Shared || !crystalline_core::is_index_path(rel_path)
}

/// Two paths' case-insensitive identity: what macOS and Windows treat as one
/// path, from [`crystalline_core::fold_path_case`].
///
/// Verify rule `E009` (`crystalline_core::verify`, `format::check_domain`)
/// asks the same question about one domain's files, and the two must fold the
/// same way or the rule and this function disagree about which paths collide.
/// They call one implementation rather than being kept in step by hand.
///
/// Folding coarsely is the safe direction here: two paths folded together
/// that a filesystem would keep apart trip the ambiguity guard in
/// [`detect_local_changes`], which then changes nothing at all.
fn fold_case(path: &str) -> String {
    crystalline_core::fold_path_case(path)
}

/// The io error under a walk error, with its operating system code intact (a
/// plain `From` drops it, and error 4395 is recognised by its code). A loop
/// error has no io error beneath it and converts the usual way.
fn walk_io_error(err: walkdir::Error) -> std::io::Error {
    if err.io_error().is_none() {
        return std::io::Error::from(err);
    }
    err.into_io_error()
        .unwrap_or_else(|| std::io::Error::other("the folder walk failed"))
}

/// The forward-slash relative path of `path` under `root`.
fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;
    use crate::digests::DigestMemory;
    use crate::state::BaseStamp;
    use std::sync::Arc;

    fn stamp_for(bytes: &[u8]) -> BaseStamp {
        BaseStamp {
            sha256: crate::state::sha256_hex(bytes),
            size: bytes.len() as u64,
        }
    }

    fn write(dir: &Path, rel: &str, bytes: &[u8]) {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }

    /// Detection for a domain that keeps its generated indexes local: the
    /// default, and what every MANIFEST that declares nothing gets.
    fn local(dir: &Path, base: &BTreeMap<String, BaseStamp>) -> LocalChanges {
        detect_local_changes_with(
            dir,
            base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            None,
            None,
        )
        .unwrap()
    }

    /// Detection for a domain that lets them travel.
    fn shared(dir: &Path, base: &BTreeMap<String, BaseStamp>) -> LocalChanges {
        detect_local_changes_with(
            dir,
            base,
            GeneratedIndexes::Shared,
            ReflectionMode::Off,
            None,
            None,
        )
        .unwrap()
    }

    fn reflecting(dir: &Path, base: &BTreeMap<String, BaseStamp>) -> LocalChanges {
        detect_local_changes_with(
            dir,
            base,
            GeneratedIndexes::Local,
            ReflectionMode::Effective,
            None,
            None,
        )
        .unwrap()
    }

    // --- the reflection mode -----------------------------------------------

    #[test]
    fn with_reflection_on_nothing_under_reflections_is_ever_shared() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/a.md", b"alpha");
        write(dir.path(), "reflections/guides/deploying.md", b"page");
        write(
            dir.path(),
            "reflections/guides/deploying.threads.md",
            b"threads",
        );
        write(dir.path(), "reflections/PACT.md", b"pact");
        write(
            dir.path(),
            "Reflections/cased.md",
            b"one folder on APFS and NTFS",
        );
        let result = reflecting(dir.path(), &BTreeMap::new());
        let paths: Vec<&str> = result.changes.iter().map(|c| c.path()).collect();
        assert_eq!(paths, ["notes/a.md"]);
        // Nor read, which is why the rows of the Reflection seed no digest.
        assert_eq!(walk_log::take_reads(dir.path()), ["notes/a.md"]);
    }

    #[test]
    fn a_base_that_recorded_reflections_proposes_no_deletion() {
        // The phantom-deletion class: the base snapshot recorded files under
        // reflections/ from before the switch (or from a pull), the walk no
        // longer reports them, and a filter on the walk alone would propose
        // deleting every one of them upstream.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/a.md", b"alpha");
        let base = base_of(&[
            ("notes/a.md", b"alpha"),
            ("reflections/old.md", b"gone locally"),
        ]);
        assert!(reflecting(dir.path(), &base).changes.is_empty());
    }

    #[test]
    fn with_reflection_off_the_folder_is_ordinary_knowledge() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "reflections/a.md",
            b"an engram in an ordinary folder",
        );
        let paths: Vec<String> = local(dir.path(), &BTreeMap::new())
            .changes
            .iter()
            .map(|c| c.path().to_string())
            .collect();
        assert_eq!(paths, ["reflections/a.md"]);
    }

    #[test]
    fn detection_reads_the_switch_from_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let manifest: &[u8] = b"---\ntype: manifest\ntitle: eng\nreflection: on\n---\n\n## Scope\n\n- s\n\n## When to Use\n\n- w\n";
        write(dir.path(), "MANIFEST.md", manifest);
        write(dir.path(), "reflections/a.md", b"page");
        let base = base_of(&[("MANIFEST.md", manifest)]);
        assert!(
            detect_local_changes(dir.path(), &base)
                .unwrap()
                .changes
                .is_empty()
        );
    }

    #[test]
    fn the_share_path_follows_the_mode_it_is_handed() {
        // `_against` is what every share calls. It never reads the MANIFEST:
        // a pending switch arrives as Off, so the engrams still under
        // reflections/ keep being shared.
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "MANIFEST.md",
            b"---\ntype: manifest\ntitle: eng\nreflection: on\n---\n\n## Scope\n\n- s\n\n## When to Use\n\n- w\n",
        );
        write(
            dir.path(),
            "reflections/a.md",
            b"an engram that waits to move out",
        );
        let on = detect_local_changes_against(
            dir.path(),
            &BTreeMap::new(),
            state.path(),
            ReflectionMode::Effective,
        )
        .unwrap();
        assert!(on.changes.iter().all(|c| c.path() != "reflections/a.md"));
        let pending = detect_local_changes_against(
            dir.path(),
            &BTreeMap::new(),
            state.path(),
            ReflectionMode::Off,
        )
        .unwrap();
        assert!(
            pending
                .changes
                .iter()
                .any(|c| c.path() == "reflections/a.md"),
            "a pending switch still shares it"
        );
    }

    /// A write the daemon was killed in the middle of leaves its temp file
    /// behind; it is hidden, so no share ever proposes it.
    #[test]
    fn a_hidden_temp_file_left_by_a_crash_is_not_a_change() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/a.md", b"alpha");
        write(dir.path(), "assets/shot.png", b"png");
        let base = base_of(&[("notes/a.md", b"alpha"), ("assets/shot.png", b"png")]);
        for target in ["notes/a.md", "assets/shot.png", "index.md"] {
            let tmp = crystalline_core::path::hidden_temp_path(&dir.path().join(target), "tmp");
            std::fs::write(&tmp, b"half written").unwrap();
        }
        let result = local(dir.path(), &base);
        assert!(result.changes.is_empty(), "{:?}", result.changes);
    }

    /// A base snapshot of `(path, content)` pairs, the content stamped the way
    /// a pull would have recorded it.
    fn base_of(entries: &[(&str, &[u8])]) -> BTreeMap<String, BaseStamp> {
        entries
            .iter()
            .map(|(rel, bytes)| ((*rel).to_string(), stamp_for(bytes)))
            .collect()
    }

    // --- the generated-index switch ----------------------------------------

    #[test]
    fn an_upgraded_repository_proposes_nothing_about_an_index_it_already_recorded() {
        // Day one of every repository that pulled an index before the switch
        // existed: the base snapshot holds `runbooks/index.md`, the file is on
        // disk, and the domain declares nothing, so the policy is `local`. The
        // share must propose NOTHING about it in either direction.
        //
        // This is the test that fails loudest when the exclusion is applied to
        // the walk alone: the walk stops seeing the index, the base-key loop
        // still expects it, and the difference is reported as a deletion of a
        // file that is sitting right there.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "runbooks/index.md", b"# Contents");
        write(dir.path(), "runbooks/a.md", b"alpha");
        let base = base_of(&[
            ("runbooks/index.md", b"# Contents"),
            ("runbooks/a.md", b"alpha"),
        ]);

        let result = local(dir.path(), &base);

        assert_eq!(
            result.changes,
            Vec::new(),
            "an index recorded in the base snapshot and present on disk is not a change"
        );
    }

    #[test]
    fn a_locally_kept_index_is_not_a_deletion_even_once_it_leaves_the_disk() {
        // The same subtraction, with the file actually gone. Still nothing:
        // the path does not take part in detection at all, so there is no
        // deletion to propose and no upstream copy to chase.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "runbooks/a.md", b"alpha");
        let base = base_of(&[
            ("index.md", b"# Contents"),
            ("runbooks/index.md", b"# Contents"),
            ("runbooks/a.md", b"alpha"),
        ]);

        let result = local(dir.path(), &base);

        assert_eq!(result.changes, Vec::new());
    }

    #[test]
    fn a_locally_kept_index_is_neither_an_addition_nor_a_modification() {
        // The other two directions, both with the engram beside the listing
        // proving detection still works: a freshly generated index with no base
        // entry, and a regenerated one whose recorded content moved on.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "index.md",
            b"# Contents\n\n* [A](runbooks/a.md)",
        );
        write(dir.path(), "runbooks/index.md", b"# Contents, regenerated");
        write(dir.path(), "runbooks/a.md", b"alpha, edited");
        let base = base_of(&[
            ("runbooks/index.md", b"# Contents"),
            ("runbooks/a.md", b"alpha"),
        ]);

        let result = local(dir.path(), &base);

        assert_eq!(result.changes.len(), 1, "{:?}", result.changes);
        assert_eq!(result.changes[0].path(), "runbooks/a.md");
        assert_eq!(result.index_count(), 0);
        assert_eq!(result.substantive_count(), 1);
    }

    #[test]
    fn detection_is_quiet_about_a_local_index_however_often_it_is_asked() {
        // "On the first share and on every share after." Detection carries no
        // state, so the pin is that a second pass over the same tree and the
        // same base snapshot - which is what a domain sits at once a share
        // carried its engrams and left the listings behind - says nothing new.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "index.md", b"# Contents");
        write(dir.path(), "a.md", b"alpha");
        let base = base_of(&[("index.md", b"# Contents, as pulled"), ("a.md", b"alpha")]);

        assert_eq!(local(dir.path(), &base).changes, Vec::new());
        write(dir.path(), "index.md", b"# Contents, regenerated again");
        assert_eq!(local(dir.path(), &base).changes, Vec::new());
    }

    #[test]
    fn a_shared_index_still_travels_in_every_direction() {
        // The switch the other way round is today's behaviour exactly: an
        // index is an ordinary entry, added, modified and deleted like any
        // other file.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "index.md", b"# Contents, regenerated");
        write(dir.path(), "runbooks/index.md", b"# Contents, new");
        let base = base_of(&[
            ("index.md", b"# Contents"),
            ("archive/index.md", b"# Contents"),
        ]);

        let result = shared(dir.path(), &base);

        let described: Vec<(&str, &str)> = result
            .changes
            .iter()
            .map(|c| {
                let kind = match c {
                    LocalChange::Added { .. } => "added",
                    LocalChange::Modified { .. } => "modified",
                    LocalChange::Deleted { .. } => "deleted",
                };
                (c.path(), kind)
            })
            .collect();
        assert_eq!(
            described,
            vec![
                ("archive/index.md", "deleted"),
                ("index.md", "modified"),
                ("runbooks/index.md", "added"),
            ]
        );
    }

    #[test]
    fn participation_is_the_same_question_for_a_walked_path_and_a_base_key() {
        // The predicate itself, stated once so a later reader can see both
        // halves of the switch at a glance.
        for indexes in [GeneratedIndexes::Local, GeneratedIndexes::Shared] {
            assert!(participates_in_change_detection("runbooks/a.md", indexes));
            assert!(participates_in_change_detection(
                ".crystalline.yaml",
                indexes
            ));
            assert!(!participates_in_change_detection("log.md", indexes));
            assert!(!participates_in_change_detection(
                "runbooks/log.md",
                indexes
            ));
            assert!(!participates_in_change_detection(
                ".github/workflows/ci.yml",
                indexes
            ));
        }
        for rel in ["index.md", "runbooks/index.md"] {
            assert!(!participates_in_change_detection(
                rel,
                GeneratedIndexes::Local
            ));
            assert!(participates_in_change_detection(
                rel,
                GeneratedIndexes::Shared
            ));
        }
    }

    #[test]
    fn fresh_directory_against_empty_base_reports_every_file_as_added_with_a_hash() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/one.md", b"one");
        write(dir.path(), "notes/two.md", b"two");

        let result = detect_local_changes(dir.path(), &BTreeMap::new()).unwrap();

        let mut changes = result.changes;
        changes.sort_by(|a, b| a.path().cmp(b.path()));
        assert_eq!(changes.len(), 2);
        match &changes[0] {
            LocalChange::Added { path, sha256 } => {
                assert_eq!(path, "notes/one.md");
                assert_eq!(sha256, &crate::state::sha256_hex(b"one"));
            }
            other => panic!("expected Added, got {other:?}"),
        }
        match &changes[1] {
            LocalChange::Added { path, sha256 } => {
                assert_eq!(path, "notes/two.md");
                assert_eq!(sha256, &crate::state::sha256_hex(b"two"));
            }
            other => panic!("expected Added, got {other:?}"),
        }
        assert!(result.skipped_large.is_empty());
    }

    /// A markdown file this machine wrote as LF over an origin base held as
    /// CRLF is not a local change; an edit of it still is, and so is the same
    /// file when no base copy is there to say what the stamp was.
    #[test]
    fn an_lf_rewrite_of_a_crlf_base_is_not_a_local_change_but_an_edit_is() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let rel = "notes/one.md";
        let crlf = b"---\r\ntitle: One\r\n---\r\n\r\nBody.\r\n";
        crate::state::write_base_file(state.path(), rel, crlf).unwrap();
        let mut base = BTreeMap::new();
        base.insert(rel.to_string(), stamp_for(crlf));

        write(dir.path(), rel, b"---\ntitle: One\n---\n\nBody.\n");
        let result =
            detect_local_changes_against(dir.path(), &base, state.path(), ReflectionMode::Off)
                .unwrap();
        assert!(result.changes.is_empty(), "{:?}", result.changes);
        let raw = detect_local_changes(dir.path(), &base).unwrap();
        assert_eq!(raw.changes.len(), 1, "without base copies it is raw bytes");

        write(dir.path(), rel, b"---\ntitle: One\n---\n\nEdited.\n");
        let result =
            detect_local_changes_against(dir.path(), &base, state.path(), ReflectionMode::Off)
                .unwrap();
        assert!(
            matches!(&result.changes[..], [LocalChange::Modified { path, .. }] if path == rel),
            "{:?}",
            result.changes
        );
    }

    const CRLF_DOC: &[u8] = b"---\r\ntitle: One\r\n---\r\n\r\nBody.\r\n";
    const LF_DOC: &[u8] = b"---\ntitle: One\n---\n\nBody.\n";

    #[test]
    fn a_case_only_rename_of_a_crlf_origin_file_is_no_change() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        crate::state::write_base_file(state.path(), "Notes/A.md", CRLF_DOC).unwrap();
        let mut base = BTreeMap::new();
        base.insert("Notes/A.md".to_string(), stamp_for(CRLF_DOC));
        write(dir.path(), "notes/A.md", LF_DOC);

        let result = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            Some(state.path()),
            None,
        )
        .unwrap();
        assert!(result.changes.is_empty(), "{:?}", result.changes);
        assert_eq!(
            result.disk_paths.get("Notes/A.md").map(String::as_str),
            Some("notes/A.md"),
            "the base key was adopted"
        );

        // With the digest recorded no base copy is needed.
        let digests = BTreeMap::from([(
            "Notes/A.md".to_string(),
            crate::state::lf_digest("Notes/A.md", CRLF_DOC).unwrap(),
        )]);
        let result = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            None,
            Some(&digests),
        )
        .unwrap();
        assert!(result.changes.is_empty(), "{:?}", result.changes);

        // A real edit under the new case is still a modification.
        write(
            dir.path(),
            "notes/A.md",
            b"---\ntitle: One\n---\n\nEdited.\n",
        );
        let result = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            Some(state.path()),
            Some(&digests),
        )
        .unwrap();
        assert!(
            matches!(&result.changes[..], [LocalChange::Modified { path, .. }] if path == "Notes/A.md"),
            "{:?}",
            result.changes
        );
    }

    #[test]
    fn a_renamed_crlf_origin_file_pairs_as_a_rename() {
        let dir = tempfile::tempdir().unwrap();
        let mut base = BTreeMap::new();
        base.insert("a.md".to_string(), stamp_for(CRLF_DOC));
        write(dir.path(), "b.md", LF_DOC);
        let digests = BTreeMap::from([(
            "a.md".to_string(),
            crate::state::lf_digest("a.md", CRLF_DOC).unwrap(),
        )]);

        let result = local(dir.path(), &base);
        assert!(pair_renames(&result, &base).is_empty());
        assert_eq!(
            pair_renames_with(&result, &base, &digests),
            vec![("a.md".to_string(), "b.md".to_string())]
        );
    }

    #[test]
    fn an_untouched_crlf_origin_file_is_read_once_per_walk() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let rel = "notes/one.md";
        crate::state::write_base_file(state.path(), rel, CRLF_DOC).unwrap();
        let mut base = BTreeMap::new();
        base.insert(rel.to_string(), stamp_for(CRLF_DOC));
        write(dir.path(), rel, LF_DOC);
        let digests = BTreeMap::from([(
            rel.to_string(),
            crate::state::lf_digest(rel, CRLF_DOC).unwrap(),
        )]);
        let reads = || crate::state::BASE_READS.with(|c| c.get());

        let before = reads();
        let result = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            Some(state.path()),
            Some(&digests),
        )
        .unwrap();
        assert!(result.changes.is_empty());
        assert_eq!(reads() - before, 0, "the recorded digest needs no read");

        let before = reads();
        let empty = BTreeMap::new();
        let result = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            Some(state.path()),
            Some(&empty),
        )
        .unwrap();
        assert!(result.changes.is_empty());
        assert_eq!(reads() - before, 1, "no digest: one base copy read");
    }

    #[test]
    fn unchanged_file_same_size_and_content_reports_no_change() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/one.md", b"stable content");
        let mut base = BTreeMap::new();
        base.insert("notes/one.md".to_string(), stamp_for(b"stable content"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert!(result.changes.is_empty(), "{:?}", result.changes);
    }

    #[test]
    fn rewritten_identical_content_reports_no_change_regardless_of_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let rel = "notes/one.md";
        write(dir.path(), rel, b"stable content");
        let mut base = BTreeMap::new();
        base.insert(rel.to_string(), stamp_for(b"stable content"));

        // Rewrite with identical bytes; this changes mtime but not content.
        std::thread::sleep(std::time::Duration::from_millis(10));
        write(dir.path(), rel, b"stable content");

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert!(result.changes.is_empty(), "{:?}", result.changes);
    }

    #[test]
    fn same_size_different_content_reports_modified() {
        let dir = tempfile::tempdir().unwrap();
        let rel = "notes/one.md";
        write(dir.path(), rel, b"aaaaaaaa");
        let mut base = BTreeMap::new();
        base.insert(rel.to_string(), stamp_for(b"bbbbbbbb"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert_eq!(result.changes.len(), 1);
        match &result.changes[0] {
            LocalChange::Modified { path, sha256 } => {
                assert_eq!(path, rel);
                assert_eq!(sha256, &crate::state::sha256_hex(b"aaaaaaaa"));
            }
            other => panic!("expected Modified, got {other:?}"),
        }
    }

    #[test]
    fn different_size_content_reports_modified() {
        let dir = tempfile::tempdir().unwrap();
        let rel = "notes/one.md";
        write(dir.path(), rel, b"a longer rewritten body");
        let mut base = BTreeMap::new();
        base.insert(rel.to_string(), stamp_for(b"short"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert_eq!(result.changes.len(), 1);
        assert!(matches!(&result.changes[0], LocalChange::Modified { .. }));
    }

    #[test]
    fn file_absent_on_disk_but_present_in_base_reports_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut base = BTreeMap::new();
        base.insert("notes/gone.md".to_string(), stamp_for(b"was here"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert_eq!(result.changes.len(), 1);
        match &result.changes[0] {
            LocalChange::Deleted { path } => assert_eq!(path, "notes/gone.md"),
            other => panic!("expected Deleted, got {other:?}"),
        }
    }

    #[test]
    fn dot_files_and_dot_directories_are_skipped_at_any_depth() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".hidden-file.md", b"secret");
        write(dir.path(), ".git/config", b"secret");
        write(dir.path(), "notes/.hidden-nested.md", b"secret");
        write(dir.path(), "notes/visible.md", b"visible");

        let result = detect_local_changes(dir.path(), &BTreeMap::new()).unwrap();
        let paths: Vec<&str> = result.changes.iter().map(|c| c.path()).collect();
        assert_eq!(paths, vec!["notes/visible.md"], "{paths:?}");
    }

    #[test]
    fn every_non_hidden_extension_is_included_regardless_of_type() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".crystalline.yaml", b"config: true");
        write(dir.path(), "assets/logo.png", b"binary-ish content");
        write(dir.path(), "MANIFEST.md", b"# Manifest");

        let result = detect_local_changes(dir.path(), &BTreeMap::new()).unwrap();
        let mut paths: Vec<&str> = result.changes.iter().map(|c| c.path()).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![".crystalline.yaml", "MANIFEST.md", "assets/logo.png"]
        );
    }

    #[test]
    fn nested_directories_produce_forward_slash_paths() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a/b/c/deep.md", b"deep content");

        let result = detect_local_changes(dir.path(), &BTreeMap::new()).unwrap();
        assert_eq!(result.changes.len(), 1);
        assert_eq!(result.changes[0].path(), "a/b/c/deep.md");
        assert!(!result.changes[0].path().contains('\\'));
    }

    #[test]
    fn oversize_file_is_reported_as_skipped_large_not_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let oversized = vec![0u8; (MAX_SHARED_FILE_BYTES + 1) as usize];
        write(dir.path(), "notes/huge.md", &oversized);

        let result = detect_local_changes(dir.path(), &BTreeMap::new()).unwrap();
        assert!(result.changes.is_empty());
        assert_eq!(
            result.skipped_large,
            vec![("notes/huge.md".to_string(), oversized.len() as u64)]
        );
    }

    #[test]
    fn is_excluded_path_covers_hidden_paths_and_the_activity_log_but_not_the_index() {
        // The fixed ingestion rule, the one a pull applies whatever the domain
        // declares: a generated directory index comes down and is recorded,
        // at the root and anywhere below it, so a domain that shares its
        // listings has a base entry to measure the next one against and a
        // domain that keeps them local has an inert row. The activity log
        // never comes down, and neither does anything hidden.
        assert!(!is_excluded_path("index.md"));
        assert!(!is_excluded_path("runbooks/index.md"));
        assert!(is_excluded_path("log.md"));
        assert!(is_excluded_path("runbooks/log.md"));
        assert!(is_excluded_path(".github/workflows/ci.yml"));
        assert!(!is_excluded_path("runbooks/restart.md"));
        assert!(!is_excluded_path(".crystalline.yaml"));
    }

    #[test]
    fn generated_indexes_are_walked_like_any_other_file_and_logs_are_not() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "index.md", b"# Contents");
        write(dir.path(), "runbooks/index.md", b"# Contents");
        write(dir.path(), "runbooks/log.md", b"* something happened");
        write(dir.path(), "runbooks/restart.md", b"restart it");

        let result = shared(dir.path(), &BTreeMap::new());
        let mut paths: Vec<&str> = result.changes.iter().map(|c| c.path()).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec!["index.md", "runbooks/index.md", "runbooks/restart.md"]
        );
    }

    #[test]
    fn a_change_set_splits_into_real_work_and_index_refreshes() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "index.md", b"# Contents");
        write(dir.path(), "runbooks/index.md", b"# Contents");
        write(dir.path(), "runbooks/restart.md", b"restart it");

        let result = shared(dir.path(), &BTreeMap::new());
        assert_eq!(result.changes.len(), 3);
        assert_eq!(result.substantive_count(), 1);
        assert_eq!(result.index_count(), 2);
    }

    #[test]
    fn an_index_only_change_set_counts_as_no_real_work() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "index.md", b"# Contents");

        let result = shared(dir.path(), &BTreeMap::new());
        assert_eq!(result.substantive_count(), 0);
        assert_eq!(result.index_count(), 1);
        assert!(result.changes[0].is_generated_index());
    }

    #[test]
    fn is_hidden_path_is_true_for_a_hidden_file_at_root() {
        assert!(is_hidden_path(".gitignore"));
    }

    #[test]
    fn is_hidden_path_is_true_for_a_file_under_a_hidden_directory() {
        assert!(is_hidden_path(".github/workflows/ci.yml"));
    }

    #[test]
    fn is_hidden_path_is_true_for_a_nested_hidden_directory() {
        assert!(is_hidden_path("notes/.trash/old.md"));
    }

    #[test]
    fn is_hidden_path_is_false_for_an_ordinary_nested_file() {
        assert!(!is_hidden_path("notes/a/b/deep.md"));
    }

    #[test]
    fn is_hidden_path_makes_an_exception_for_the_domain_config_file_at_root() {
        assert!(!is_hidden_path(".crystalline.yaml"));
    }

    #[test]
    fn is_hidden_path_makes_an_exception_for_the_domain_config_file_nested_under_a_visible_dir() {
        assert!(!is_hidden_path("notes/.crystalline.yaml"));
    }

    #[test]
    fn is_hidden_path_still_hides_the_domain_config_file_under_a_hidden_directory() {
        // The domain config file's own name is exempt, but a hidden ancestor
        // directory still hides it: the walk would have pruned `.config`
        // before ever reaching the file inside it.
        assert!(is_hidden_path(".config/.crystalline.yaml"));
    }

    #[test]
    fn rename_pairing_matches_an_added_hash_against_a_deleted_base_hash() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/new-name.md", b"moved content");
        let mut base = BTreeMap::new();
        base.insert("notes/old-name.md".to_string(), stamp_for(b"moved content"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        let pairs = pair_renames(&result, &base);
        assert_eq!(
            pairs,
            vec![(
                "notes/old-name.md".to_string(),
                "notes/new-name.md".to_string()
            )]
        );
    }

    #[test]
    fn no_pairing_when_added_and_deleted_hashes_differ() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/new-name.md", b"brand new content");
        let mut base = BTreeMap::new();
        base.insert(
            "notes/old-name.md".to_string(),
            stamp_for(b"entirely different content"),
        );

        let result = detect_local_changes(dir.path(), &base).unwrap();
        let pairs = pair_renames(&result, &base);
        assert!(pairs.is_empty(), "{pairs:?}");
    }

    // --- case-only path differences ---
    //
    // The team repository these are named for held
    // `classes/Platform.Components.Common` and
    // `classes/platform.components.common` at once; a merged pull request
    // collapsed each pair into the properly-cased spelling as a rename with no
    // content change. Every base snapshot below plays the part of a member who
    // pulled before that landed, so it carries the old spelling while the disk
    // carries the new one. The base is in memory, and only ever one file lands
    // on disk, so these run identically on a case-insensitive filesystem and a
    // case-sensitive one.

    const BASE_SPELLING: &str = "classes/Platform.Components.Common/CustomHeaderModule.md";
    const DISK_SPELLING: &str = "classes/platform.components.common/CustomHeaderModule.md";

    #[test]
    fn a_case_only_path_difference_with_identical_content_is_not_a_change_at_all() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), DISK_SPELLING, b"header module");
        let mut base = BTreeMap::new();
        base.insert(BASE_SPELLING.to_string(), stamp_for(b"header module"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert!(
            result.changes.is_empty(),
            "a case-only difference is the same file: {:?}",
            result.changes
        );
    }

    #[test]
    fn a_case_only_path_difference_with_new_content_is_one_modified_at_the_base_spelling() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), DISK_SPELLING, b"header module, revised");
        let mut base = BTreeMap::new();
        base.insert(BASE_SPELLING.to_string(), stamp_for(b"header module"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert_eq!(
            result.changes,
            vec![LocalChange::Modified {
                path: BASE_SPELLING.to_string(),
                sha256: crate::state::sha256_hex(b"header module, revised"),
            }],
            "expected one Modified carrying the base spelling"
        );
        // The reported path is one the walk never saw, so on a case-sensitive
        // filesystem it opens nothing. Every reader has to go through
        // `disk_path`, and it has to lead to the file that is really there.
        assert_eq!(result.disk_path(BASE_SPELLING), DISK_SPELLING);
        assert!(
            dir.path().join(result.disk_path(BASE_SPELLING)).is_file(),
            "the path a share reads through must exist on this filesystem"
        );
        assert_eq!(result.disk_path("notes/untouched.md"), "notes/untouched.md");
    }

    #[test]
    fn an_adoption_that_reports_no_change_still_records_where_the_file_is() {
        // A replayed layer can hand a recorded path back long after the share
        // that made it, and that path is the base spelling. The map has to
        // cover adoptions that produced nothing, or that replay reads a path
        // that does not exist.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), DISK_SPELLING, b"header module");
        let mut base = BTreeMap::new();
        base.insert(BASE_SPELLING.to_string(), stamp_for(b"header module"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert!(result.changes.is_empty(), "{:?}", result.changes);
        assert_eq!(result.disk_path(BASE_SPELLING), DISK_SPELLING);
    }

    #[test]
    fn a_base_spelling_left_behind_by_a_checkout_is_not_offered_for_deletion() {
        // The colleague's repository as it stood BEFORE the pull request
        // collapsed the pair: the base carries both spellings, and a macOS
        // checkout could only ever hold one of them. The one it holds matches
        // byte-exactly; the other is not gone, it was never written. Offering
        // to delete it is offering to delete the file on screen.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), DISK_SPELLING, b"header module");
        let mut base = BTreeMap::new();
        base.insert(DISK_SPELLING.to_string(), stamp_for(b"header module"));
        base.insert(BASE_SPELLING.to_string(), stamp_for(b"header module"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert!(
            result.changes.is_empty(),
            "no deletion may be proposed for a spelling this checkout could not hold: {:?}",
            result.changes
        );
    }

    #[test]
    fn a_deletion_is_still_reported_when_no_spelling_of_it_is_on_disk() {
        // The suppression above must not swallow a real deletion: with neither
        // spelling on disk there is no file the pair could be standing for.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "classes/kept.md", b"kept");
        let mut base = BTreeMap::new();
        base.insert("classes/kept.md".to_string(), stamp_for(b"kept"));
        base.insert(DISK_SPELLING.to_string(), stamp_for(b"header module"));
        base.insert(BASE_SPELLING.to_string(), stamp_for(b"header module"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        let mut paths: Vec<&str> = result.changes.iter().map(|c| c.path()).collect();
        paths.sort_unstable();
        assert_eq!(paths, vec![BASE_SPELLING, DISK_SPELLING]);
        assert!(
            result
                .changes
                .iter()
                .all(|c| matches!(c, LocalChange::Deleted { .. })),
            "{:?}",
            result.changes
        );
    }

    #[test]
    fn a_genuine_deletion_beside_a_case_only_difference_reports_only_the_genuine_one() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), DISK_SPELLING, b"header module");
        let mut base = BTreeMap::new();
        base.insert(BASE_SPELLING.to_string(), stamp_for(b"header module"));
        base.insert("classes/retired.md".to_string(), stamp_for(b"retired"));

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert_eq!(
            result.changes,
            vec![LocalChange::Deleted {
                path: "classes/retired.md".to_string(),
            }]
        );
    }

    #[test]
    fn a_case_only_rename_landing_upstream_leaves_a_clean_local_status() {
        // The report itself: after the upstream rename landed, `status`
        // showed two deletions of files sitting on the member's disk, and
        // the share dialog offered to publish them.
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "classes/platform.components.common/CustomHeaderModule.md",
            b"header module",
        );
        write(
            dir.path(),
            "classes/platform.components.utils/DateUtils.md",
            b"date utils",
        );
        let mut base = BTreeMap::new();
        base.insert(
            "classes/Platform.Components.Common/CustomHeaderModule.md".to_string(),
            stamp_for(b"header module"),
        );
        base.insert(
            "classes/Platform.Components.Utils/DateUtils.md".to_string(),
            stamp_for(b"date utils"),
        );

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert!(
            result.changes.is_empty(),
            "no deletion may be proposed for a file that is on disk: {:?}",
            result.changes
        );
    }

    #[test]
    fn two_base_keys_folding_together_are_ambiguous_and_refuse_the_plan() {
        // A repository genuinely holding both spellings, and a disk file
        // under a third. A case-insensitive filesystem answers "a file is
        // there" for both base spellings, so neither may be proposed for
        // deletion; guessing which one the disk file stands for is worse
        // than stopping, so the plan stops and names both.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), DISK_SPELLING, b"header module");
        let mut base = BTreeMap::new();
        base.insert(BASE_SPELLING.to_string(), stamp_for(b"header module"));
        base.insert(
            "classes/PLATFORM.COMPONENTS.COMMON/CustomHeaderModule.md".to_string(),
            stamp_for(b"header module"),
        );

        let err = detect_local_changes(dir.path(), &base)
            .expect_err("two spellings in the base must refuse the plan");
        let text = err.to_string();
        assert!(text.contains(BASE_SPELLING), "{text}");
        assert!(
            text.contains("classes/PLATFORM.COMPONENTS.COMMON/CustomHeaderModule.md"),
            "{text}"
        );
        assert!(text.contains("differ only in letter case"), "{text}");
        // Renaming one spelling upstream would let a pull here remove the
        // one file both spellings share, so the advice keeps every name.
        assert!(!text.contains("Rename one"), "{text}");
        assert!(
            text.contains("a new name that differs in more than letter case"),
            "{text}"
        );
    }

    #[test]
    fn a_case_collision_in_the_base_is_refused_not_deleted() {
        // The team repository holds `notes/A.md` and `notes/a.md`; the
        // working tree holds one file under the folder spelled `Notes`. No
        // spelling matches exactly, so the old code proposed deleting both.
        // The answer is the same on every filesystem: a refusal naming both.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "Notes/a.md", b"alpha");
        let mut base = BTreeMap::new();
        base.insert("notes/A.md".to_string(), stamp_for(b"alpha"));
        base.insert("notes/a.md".to_string(), stamp_for(b"other alpha"));

        let err = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            None,
            None,
        )
        .expect_err("a case collision in the base must refuse the plan");
        let text = err.to_string();
        assert!(
            text.contains("'notes/A.md' and 'notes/a.md'"),
            "both spellings must be named: {text}"
        );
    }

    #[test]
    fn a_base_key_present_on_disk_exactly_is_never_adopted_by_another_spelling() {
        // Only reachable on a case-sensitive filesystem, where the two files
        // legitimately coexist, so the test builds the situation the walk
        // would see rather than requiring one: the exact match wins and the
        // other spelling is a genuine addition.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/Alpha.md", b"alpha");
        let mut base = BTreeMap::new();
        base.insert("notes/Alpha.md".to_string(), stamp_for(b"alpha"));

        let sensitive = {
            let probe = dir.path().join("notes/alpha.md");
            std::fs::write(&probe, b"lowercase alpha").unwrap();
            std::fs::read(dir.path().join("notes/Alpha.md")).unwrap() == b"alpha"
        };
        if !sensitive {
            // A case-insensitive filesystem just overwrote `notes/Alpha.md`
            // rather than making a second file, so there is no pair here to
            // test with. Say so: a test that returns in silence reads exactly
            // like a test that checked something.
            eprintln!(
                "skipped: this filesystem is case-insensitive, so the two spellings cannot coexist"
            );
            return;
        }

        let result = detect_local_changes(dir.path(), &base).unwrap();
        assert_eq!(
            result.changes,
            vec![LocalChange::Added {
                path: "notes/alpha.md".to_string(),
                sha256: crate::state::sha256_hex(b"lowercase alpha"),
            }]
        );
    }

    // --- a walk never turns an error into a deletion ---

    /// Takes every right away from the folder `path`; returns false when the
    /// process is root (or the filesystem ignores modes) and it has no effect.
    #[cfg(unix)]
    fn deny(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::read_dir(path).is_err()
    }

    #[cfg(unix)]
    fn restore(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_the_walk_cannot_list_refuses_the_plan_and_names_it() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/a.md", b"alpha");
        write(dir.path(), "decisions/b.md", b"beta");
        let base = base_of(&[("notes/a.md", b"alpha"), ("decisions/b.md", b"beta")]);
        let locked = dir.path().join("decisions");
        if !deny(&locked) {
            restore(&locked);
            eprintln!("skipped: permissions are not enforced for this user");
            return;
        }
        let result = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            None,
            None,
        );
        restore(&locked);
        let err = result.expect_err("an unreadable folder must refuse the plan");
        assert!(err.to_string().contains("decisions"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_exists_but_cannot_be_read_is_not_a_deletion() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/a.md", b"alpha");
        write(dir.path(), "notes/b.md", b"beta");
        let base = base_of(&[("notes/a.md", b"alpha"), ("notes/b.md", b"beta")]);
        let file = dir.path().join("notes/b.md");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&file).is_ok() {
            eprintln!("skipped: permissions are not enforced for this user");
            return;
        }
        let result = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            None,
            None,
        );
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let err = result.expect_err("an unreadable file must refuse the plan");
        assert!(err.to_string().contains("notes/b.md"), "{err}");
    }

    /// A base file the walk cannot reach through a link is on disk: it is
    /// refused with its name, never proposed for deletion.
    #[cfg(unix)]
    #[test]
    fn a_base_file_behind_a_link_is_refused_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        write(elsewhere.path(), "a.md", b"alpha");
        std::os::unix::fs::symlink(elsewhere.path(), dir.path().join("linked")).unwrap();
        write(dir.path(), "plain.md", b"plain");
        let base = base_of(&[("linked/a.md", b"alpha"), ("plain.md", b"plain")]);
        let err = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            None,
            None,
        )
        .expect_err("a file behind a link must refuse the plan");
        let text = err.to_string();
        assert!(text.contains("linked/a.md"), "{text}");
        // Moving the file out of the domain would make the next share
        // propose deleting it, so the advice is to replace the link.
        assert!(
            text.contains("Replace the link with a real folder"),
            "{text}"
        );
        assert!(!text.contains("Move it out"), "{text}");
    }

    #[test]
    fn a_base_file_that_is_really_gone_is_still_a_deletion() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "notes/a.md", b"alpha");
        let base = base_of(&[("notes/a.md", b"alpha"), ("notes/gone.md", b"gone")]);
        let result = local(dir.path(), &base);
        assert_eq!(
            result.changes,
            vec![LocalChange::Deleted {
                path: "notes/gone.md".to_string()
            }]
        );
    }

    /// A junction in the domain folder is a link std does not follow: the
    /// plan refuses cleanly and names what is behind it.
    #[cfg(windows)]
    #[test]
    fn a_junction_in_the_domain_refuses_the_plan() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        write(elsewhere.path(), "a.md", b"alpha");
        let link = dir.path().join("linked");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(elsewhere.path())
            .output()
            .unwrap();
        assert!(status.status.success(), "mklink failed");
        let base = base_of(&[("linked/a.md", b"alpha")]);
        let err = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            None,
            None,
        )
        .expect_err("a junction must refuse the plan");
        assert!(err.to_string().contains("linked"), "{err}");
    }

    #[test]
    fn the_walk_keeps_the_os_code_the_4395_check_reads() {
        // A real walk error (a root that is not there) carries the system's
        // code; a plain `From` conversion would drop it, and with it the
        // code that error 4395 is recognised by.
        let err = WalkDir::new("/definitely/not/here/crystalline")
            .into_iter()
            .next()
            .unwrap()
            .unwrap_err();
        let expected = err.io_error().and_then(|e| e.raw_os_error());
        assert!(expected.is_some());
        assert_eq!(walk_io_error(err).raw_os_error(), expected);
    }

    #[test]
    fn a_too_large_case_alias_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let big = vec![b'x'; (MAX_SHARED_FILE_BYTES + 1) as usize];
        write(dir.path(), "notes/Big.md", &big);
        let mut base = BTreeMap::new();
        base.insert("notes/big.md".to_string(), stamp_for(b"small"));
        let err = detect_local_changes_with(
            dir.path(),
            &base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            None,
            None,
        )
        .expect_err("a large alias must be refused");
        assert!(err.to_string().contains("notes/Big.md"), "{err}");
    }

    /// A base and a tree of two files that have not been touched for a minute,
    /// and an empty memory of it.
    fn settled_tree() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        BTreeMap<String, BaseStamp>,
        Arc<DigestMemory>,
    ) {
        let (root, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut base = BTreeMap::new();
        for (rel, bytes) in [("a.md", b"alpha\n"), ("b.md", b"bravo\n")] {
            std::fs::write(root.path().join(rel), bytes).unwrap();
            age(&root.path().join(rel), 60);
            base.insert(rel.to_string(), stamp_for(bytes));
        }
        let memory = Arc::new(DigestMemory::new(root.path()));
        (root, state, base, memory)
    }

    fn age(path: &Path, seconds: u64) {
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(seconds);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(then)
            .unwrap();
    }

    fn walk(
        root: &Path,
        state: &Path,
        base: &BTreeMap<String, BaseStamp>,
        memory: &Arc<DigestMemory>,
        digests: Digests,
    ) -> Result<LocalChanges, RemoteError> {
        WalkContext::remembering(memory.clone())
            .run(|| detect_local_changes_by(root, base, state, ReflectionMode::Off, digests))
    }

    /// The changed paths a report names and how many files it read for them.
    fn report(
        root: &Path,
        state: &Path,
        base: &BTreeMap<String, BaseStamp>,
        memory: &Arc<DigestMemory>,
    ) -> (Vec<String>, usize) {
        walk_log::take_reads(root);
        let found = walk(root, state, base, memory, Digests::Remembered).unwrap();
        let paths = found.changes.iter().map(|c| c.path().to_string()).collect();
        (paths, walk_log::take_reads(root).len())
    }

    #[test]
    fn a_second_report_reads_only_what_moved() {
        let (root, state, base, memory) = settled_tree();
        let (root, state) = (root.path(), state.path());
        assert_eq!(report(root, state, &base, &memory), (vec![], 2));
        assert_eq!(report(root, state, &base, &memory), (vec![], 0));

        std::fs::write(root.join("a.md"), b"ALPHA\n").unwrap();
        let changed = vec!["a.md".to_string()];
        assert_eq!(report(root, state, &base, &memory), (changed.clone(), 1));
        // Just written, so not remembered yet.
        assert_eq!(report(root, state, &base, &memory), (changed, 1));
    }

    /// An exact walk reads every file whatever is remembered, and what it read
    /// is what the next report answers from.
    #[test]
    fn an_exact_walk_reads_every_file_and_corrects_the_memory() {
        let (root, state, base, memory) = settled_tree();
        let (root, state) = (root.path(), state.path());
        memory.plant("a.md", &sha256_hex(b"something else"));
        memory.plant("b.md", &base["b.md"].sha256);
        assert_eq!(
            report(root, state, &base, &memory).0,
            ["a.md"],
            "it is wrong"
        );

        walk_log::take_reads(root);
        let exact = walk(root, state, &base, &memory, Digests::Exact).unwrap();
        assert!(exact.changes.is_empty(), "{exact:?}");
        assert_eq!(walk_log::take_reads(root), ["a.md", "b.md"]);
        assert_eq!(report(root, state, &base, &memory), (vec![], 0));
    }

    /// The promise behind the memory: whatever happened to the tree, a report
    /// says what reading every file would say.
    #[test]
    fn a_report_says_what_a_full_walk_says_through_a_series_of_edits() {
        let (root, state, base, memory) = settled_tree();
        let at = |rel: &str| root.path().join(rel);
        // Each write is aged, so the next report may remember it.
        let write = |rel: &str, bytes: &str, age_of: u64| {
            std::fs::write(at(rel), bytes).unwrap();
            age(&at(rel), age_of);
        };
        let steps: [(&str, &dyn Fn()); 8] = [
            ("nothing", &|| {}),
            ("same size edit", &|| write("a.md", "ALPHA\n", 50)),
            ("longer", &|| write("a.md", "alpha and more\n", 40)),
            ("added", &|| write("c.md", "charlie\n", 30)),
            ("deleted", &|| std::fs::remove_file(at("b.md")).unwrap()),
            ("put back", &|| write("a.md", "alpha\n", 20)),
            ("back again", &|| write("b.md", "bravo\n", 10)),
            ("emptied", &|| {
                std::fs::remove_file(at("a.md")).unwrap();
                std::fs::remove_file(at("c.md")).unwrap();
            }),
        ];
        for (step, edit) in steps {
            edit();
            // Twice: once finding the edit, once answering from the memory.
            // The full walk has no memory at hand, so it refreshes none.
            for pass in 1..=2 {
                let told = walk(
                    root.path(),
                    state.path(),
                    &base,
                    &memory,
                    Digests::Remembered,
                )
                .unwrap();
                let full = detect_local_changes_against(
                    root.path(),
                    &base,
                    state.path(),
                    ReflectionMode::Off,
                )
                .unwrap();
                assert_eq!(told, full, "{step}, pass {pass}");
            }
        }
    }

    /// An origin file held as CRLF and written here as LF is no change, also
    /// when its digest is remembered and the bytes must be read for the
    /// comparison after all.
    #[test]
    fn a_line_ending_difference_stays_no_change_from_memory() {
        let (root, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::create_dir_all(state.path().join("base")).unwrap();
        std::fs::write(state.path().join("base/a.md"), b"one\r\ntwo\r\n").unwrap();
        std::fs::write(root.path().join("a.md"), b"one\ntwo\n").unwrap();
        age(&root.path().join("a.md"), 60);
        let base = BTreeMap::from([("a.md".to_string(), stamp_for(b"one\r\ntwo\r\n"))]);
        let memory = Arc::new(DigestMemory::new(root.path()));
        for _ in 0..3 {
            let (changed, _) = report(root.path(), state.path(), &base, &memory);
            assert_eq!(changed, Vec::<String>::new());
        }
    }

    /// A memory describes one folder. It neither answers for another tree that
    /// happens to have the same names, sizes and times nor learns from it.
    #[test]
    fn a_memory_of_another_folder_is_left_alone() {
        let (root, state, base, memory) = settled_tree();
        report(root.path(), state.path(), &base, &memory);

        let other = tempfile::tempdir().unwrap();
        for (rel, bytes) in [("a.md", "ALPHA\n"), ("b.md", "bravo\n")] {
            std::fs::write(other.path().join(rel), bytes).unwrap();
            age(&other.path().join(rel), 60);
        }
        for _ in 0..2 {
            assert_eq!(
                report(other.path(), state.path(), &base, &memory),
                (vec!["a.md".to_string()], 2)
            );
        }
        assert_eq!(
            report(root.path(), state.path(), &base, &memory),
            (vec![], 0)
        );
    }

    /// A tree that cannot be compared is read once, not on every report: what
    /// a failed walk read is kept.
    #[test]
    fn a_walk_that_fails_keeps_what_it_read() {
        let (root, state, mut base, memory) = settled_tree();
        // Two spellings of one name in the base, a third one on disk.
        base.insert("notes/X.md".to_string(), stamp_for(b"x"));
        base.insert("notes/x.md".to_string(), stamp_for(b"x"));
        std::fs::create_dir_all(root.path().join("Notes")).unwrap();
        std::fs::write(root.path().join("Notes/x.md"), b"x").unwrap();
        age(&root.path().join("Notes/x.md"), 60);

        let (root, state) = (root.path(), state.path());
        for reads in [3, 0] {
            walk_log::take_reads(root);
            walk(root, state, &base, &memory, Digests::Remembered)
                .expect_err("the spellings cannot be told apart");
            assert_eq!(walk_log::take_reads(root).len(), reads);
        }
    }

    // --- a walk that asks for stats in batches ---

    const IN_BATCHES: StatPlan = StatPlan {
        batch: 8,
        threads: 3,
    };
    const ALL_AT_ONCE: StatPlan = StatPlan {
        batch: usize::MAX,
        threads: 1,
    };
    /// The plan of macOS and Linux, and what the others are compared with.
    const ONE_BY_ONE: StatPlan = StatPlan {
        batch: 1,
        threads: 1,
    };
    const PLANS: [StatPlan; 3] = [ONE_BY_ONE, IN_BATCHES, ALL_AT_ONCE];

    #[test]
    fn only_windows_asks_for_stats_in_batches() {
        let plan = StatPlan::here();
        if cfg!(windows) {
            assert!((1..=4).contains(&plan.threads), "{plan:?}");
            assert_eq!(plan.batch > 1, plan.threads > 1, "{plan:?}");
        } else {
            assert_eq!((plan.batch, plan.threads), (1, 1));
        }
    }

    /// A batch without threads would only make the stats older.
    #[test]
    fn one_core_asks_for_one_stat_at_a_time() {
        let plan = |cores| {
            let plan = StatPlan::for_cores(cores);
            (plan.batch, plan.threads)
        };
        assert_eq!(plan(1), (1, 1));
        assert_eq!(plan(2), (StatPlan::WORTH_THREADS, 2));
        assert_eq!(plan(16), (StatPlan::WORTH_THREADS, 4));
    }

    /// 50 files in nested folders, untouched for a minute, and a base in which
    /// some of them are missing, different, spelled in another letter case or
    /// gone from the disk. Two of the files are too large to share.
    fn wide_tree() -> (tempfile::TempDir, BTreeMap<String, BaseStamp>) {
        let root = tempfile::tempdir().unwrap();
        let mut base = base_of(&[("gone/a.md", b"gone"), ("part0/gone.md", b"gone")]);
        for i in 0..50 {
            let folder = format!("part{}/sub{}", i % 4, i % 3);
            let rel = format!("{folder}/note{i:02}.md");
            let bytes = format!("note {i:02}");
            write(root.path(), &rel, bytes.as_bytes());
            let path = root.path().join(&rel);
            if is_large(&rel) {
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_len(MAX_SHARED_FILE_BYTES + 1).unwrap();
            }
            age(&path, 60);
            let same = stamp_for(bytes.as_bytes());
            let other = stamp_for(format!("NOTE {i:02}").as_bytes());
            match i {
                13 => base.insert(format!("{folder}/NOTE13.md"), same),
                33 => base.insert(format!("{folder}/NOTE33.md"), other),
                27 => None,
                _ if i % 10 == 1 => None,
                _ if i % 10 == 2 => base.insert(rel, other),
                _ => base.insert(rel, same),
            };
        }
        (root, base)
    }

    fn is_large(rel: &str) -> bool {
        rel.ends_with("note07.md") || rel.ends_with("note27.md")
    }

    /// The files of `root` in the order a walk comes across them, up to the
    /// first folder it cannot list.
    fn in_walk_order(root: &Path) -> Vec<String> {
        WalkDir::new(root)
            .into_iter()
            .map_while(Result::ok)
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| rel_path(root, entry.path()))
            .collect()
    }

    /// What `walk_tree` does, with the plan of the test. Every base entry gets
    /// an LF digest here, which a real state has only for a file the origin
    /// holds as CRLF. Without one a changed file is read again from the second
    /// walk on, to compare its line endings, and these tests count the reads
    /// that the memory saves.
    fn walk_planned(
        root: &Path,
        base: &BTreeMap<String, BaseStamp>,
        memory: &DigestMemory,
        plan: StatPlan,
    ) -> Result<LocalChanges, RemoteError> {
        let lf_digests = base.keys().map(|rel| (rel.clone(), String::new()));
        walk_against(root, base, None, Some(&lf_digests.collect()), memory, plan)
    }

    fn walk_against(
        root: &Path,
        base: &BTreeMap<String, BaseStamp>,
        base_copies: Option<&Path>,
        lf_digests: Option<&BTreeMap<String, String>>,
        memory: &DigestMemory,
        plan: StatPlan,
    ) -> Result<LocalChanges, RemoteError> {
        let mut recall = Recall::begin(memory, Digests::Remembered);
        let found = compare_tree(
            root,
            base,
            GeneratedIndexes::Local,
            ReflectionMode::Off,
            base_copies,
            lf_digests,
            Some(&mut recall),
            plan,
            &mut StatTally::default(),
        );
        recall.finish(found.is_ok());
        found
    }

    #[test]
    fn a_batched_walk_reports_the_same_changes_in_the_same_order() {
        let (root, base) = wide_tree();
        let root = root.path();
        let [whole, others @ ..] =
            PLANS.map(|plan| walk_planned(root, &base, &DigestMemory::new(root), plan).unwrap());
        for batched in others {
            assert_eq!(batched.changes, whole.changes);
            assert_eq!(batched.skipped_large, whole.skipped_large);
            assert_eq!(batched.disk_paths, whole.disk_paths);
            assert_eq!(batched, whole);
        }

        let count = |is: fn(&LocalChange) -> bool| whole.changes.iter().filter(|c| is(c)).count();
        assert_eq!(count(|c| matches!(c, LocalChange::Added { .. })), 5);
        assert_eq!(count(|c| matches!(c, LocalChange::Modified { .. })), 6);
        assert_eq!(count(|c| matches!(c, LocalChange::Deleted { .. })), 2);
        assert_eq!(whole.skipped_large.len(), 2);
    }

    #[test]
    fn a_batched_walk_reads_the_same_files_in_the_same_order() {
        let (root, base) = wide_tree();
        let root = root.path();
        let mut expected = in_walk_order(root);
        expected.retain(|rel| !is_large(rel));
        assert_eq!(expected.len(), 48);
        for plan in PLANS {
            walk_planned(root, &base, &DigestMemory::new(root), plan).unwrap();
            assert_eq!(walk_log::take_reads_in_order(root), expected, "{plan:?}");
        }
    }

    /// The same without a recorded LF digest, where the base copies say what is
    /// only another line ending: the same answer from the same reads, also once
    /// the digests are remembered.
    #[test]
    fn a_batched_walk_compares_with_the_base_copies_as_well() {
        let (root, mut base) = wide_tree();
        let root = root.path();
        let state = tempfile::tempdir().unwrap();
        let order = in_walk_order(root);
        let mut rewritten = Vec::new();
        for name in ["note05.md", "note25.md"] {
            let rel = order.iter().find(|rel| rel.ends_with(name)).unwrap();
            write(root, rel, b"one\ntwo\n");
            age(&root.join(rel), 60);
            write(&state.path().join("base"), rel, b"one\r\ntwo\r\n");
            base.insert(rel.clone(), stamp_for(b"one\r\ntwo\r\n"));
            rewritten.push(rel.clone());
        }
        let [whole, others @ ..] = PLANS.map(|plan| {
            let memory = DigestMemory::new(root);
            [(); 2].map(|()| {
                let found = walk_against(root, &base, Some(state.path()), None, &memory, plan);
                (found.unwrap(), walk_log::take_reads_in_order(root))
            })
        });
        for batched in others {
            assert_eq!(batched, whole);
        }
        let [(first, _), (second, read_again)] = whole;
        assert_eq!(first, second);
        for rel in rewritten {
            assert!(first.changes.iter().all(|c| c.path() != rel), "{rel}");
            assert!(read_again.contains(&rel), "{rel}");
        }
    }

    /// Enough files for real threads: each answer is the one of its entry,
    /// also where a file is gone, however the batch is cut.
    #[test]
    fn the_stats_of_a_batched_walk_come_in_the_order_of_its_entries() {
        let root = tempfile::tempdir().unwrap();
        for i in 0..301 {
            write(root.path(), &format!("{i}.md"), &vec![b'x'; i]);
        }
        let entries: Vec<_> = WalkDir::new(root.path())
            .into_iter()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().is_file())
            .collect();
        std::fs::remove_file(root.path().join("150.md")).unwrap();
        let expected: Vec<Option<u64>> = entries
            .iter()
            .map(|entry| entry.path().file_stem().unwrap().to_str().unwrap())
            .map(|stem| stem.parse().unwrap())
            .map(|size| (size != 150).then_some(size))
            .collect();
        for threads in [0, 1, 3, 4, 64] {
            let plan = StatPlan {
                batch: 2048,
                threads,
            };
            walk_log::take_stat_threads(root.path());
            let stats = stats_of(&entries, plan);
            let asked_on = walk_log::take_stat_threads(root.path());
            assert_eq!(asked_on.len(), entries.len(), "each file once");
            let distinct: std::collections::HashSet<_> = asked_on.into_iter().collect();
            let here = distinct.contains(&std::thread::current().id());
            // 301 files in 64 parts are 5 files each, so 61 parts.
            let expected_threads = if threads == 64 { 61 } else { threads.max(1) };
            assert_eq!(distinct.len(), expected_threads);
            assert_eq!(here, threads <= 1, "{threads} threads");
            for stat in &stats {
                if let Err(e) = stat {
                    assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
                }
            }
            let sizes: Vec<_> = stats
                .iter()
                .map(|s| s.as_ref().ok().map(|m| m.len()))
                .collect();
            assert_eq!(sizes, expected, "{threads} threads");
        }
    }

    /// Takes the right to read the file `path` away; false as for [`deny`].
    #[cfg(unix)]
    fn deny_file(path: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::read(path).is_err()
    }

    /// The first file of the batch `number` (from 0) that a walk reads.
    #[cfg(unix)]
    fn read_in_batch(order: &[String], number: usize) -> usize {
        let start = number * IN_BATCHES.batch;
        // Not the very first one, so the batch has something before it.
        (start + 1..start + IN_BATCHES.batch)
            .find(|at| !is_large(&order[*at]))
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn the_first_failure_in_walk_order_wins_in_a_batched_walk() {
        let (root, mut base) = wide_tree();
        let root = root.path();
        let order = in_walk_order(root);
        let [first, second] = [1, 2].map(|number| order[read_in_batch(&order, number)].clone());
        for rel in [&first, &second] {
            base.insert(rel.clone(), stamp_for(b"another text"));
            if !deny_file(&root.join(rel)) {
                eprintln!("skipped: permissions are not enforced for this user");
                return;
            }
        }
        let [whole, others @ ..] = PLANS.map(|plan| {
            walk_planned(root, &base, &DigestMemory::new(root), plan)
                .expect_err("a file that cannot be read must refuse the plan")
                .to_string()
        });
        assert!(whole.contains(&first), "{whole}");
        for batched in others {
            assert_eq!(batched, whole);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_batched_walk_remembers_what_it_read_before_a_failure() {
        let (root, base) = wide_tree();
        let root = root.path();
        let order = in_walk_order(root);
        let at = read_in_batch(&order, 2);
        let failing = order[at].clone();
        if !deny_file(&root.join(&failing)) {
            eprintln!("skipped: permissions are not enforced for this user");
            return;
        }
        let mut until_failure = order[..=at].to_vec();
        until_failure.retain(|rel| !is_large(rel));
        for plan in PLANS {
            let memory = DigestMemory::new(root);
            for reads in [until_failure.clone(), vec![failing.clone()]] {
                walk_planned(root, &base, &memory, plan)
                    .expect_err("a file that cannot be read must refuse the plan");
                assert_eq!(walk_log::take_reads_in_order(root), reads, "{plan:?}");
            }
        }
    }

    /// The files that wait for their stat when the walk itself fails are
    /// compared first, so one of them that cannot be read is still the one
    /// that is named, and the others are remembered.
    #[cfg(unix)]
    #[test]
    fn a_batched_walk_compares_what_it_saw_before_a_folder_it_cannot_list() {
        let (root, base) = wide_tree();
        let root = root.path();
        let last = root.join(in_walk_order(root).last().unwrap());
        let locked = last.parent().unwrap();
        if !deny(locked) {
            restore(locked);
            eprintln!("skipped: permissions are not enforced for this user");
            return;
        }
        let mut before = in_walk_order(root);
        before.retain(|rel| !is_large(rel));
        let mut told = Vec::new();
        for plan in PLANS {
            let memory = DigestMemory::new(root);
            for reads in [before.clone(), Vec::new()] {
                let found = walk_planned(root, &base, &memory, plan);
                told.push((found, walk_log::take_reads_in_order(root), reads));
            }
        }
        let unread = before.last().unwrap();
        let denied = deny_file(&root.join(unread));
        let named = walk_planned(root, &base, &DigestMemory::new(root), IN_BATCHES);
        restore(locked);

        let folder = rel_path(root, locked);
        for (found, read, expected) in told {
            let err = found.expect_err("an unreadable folder must refuse the plan");
            assert!(err.to_string().contains(&folder), "{err}");
            assert_eq!(read, expected);
        }
        assert!(denied);
        let err = named.expect_err("an unreadable file must refuse the plan");
        assert!(err.to_string().contains(unread), "{err}");
    }

    /// The first file a walk reads and the last one it reads of its first
    /// batch.
    fn ends_of_first_batch(root: &Path) -> (String, String) {
        let mut order = in_walk_order(root);
        order.truncate(IN_BATCHES.batch);
        order.retain(|rel| !is_large(rel));
        (order[0].clone(), order.pop().unwrap())
    }

    /// The stat of a whole batch is older than the reads of it. A file that
    /// changes in between is remembered under the older one, so the next walk
    /// does not take the memory's word for it. One by one the stat comes after
    /// the change, and there is nothing to read again.
    #[test]
    fn a_file_that_changed_after_its_stat_is_read_again_next_time() {
        for (plan, again) in [(ONE_BY_ONE, false), (IN_BATCHES, true), (ALL_AT_ONCE, true)] {
            let (root, base) = wide_tree();
            let root = root.path();
            let (first, later) = ends_of_first_batch(root);
            let path = root.join(&later);
            walk_log::on_read(&root.join(first), move || {
                std::fs::write(&path, b"changed").unwrap();
                // Old enough to be remembered, so only the stat can tell.
                age(&path, 30);
            });

            let memory = DigestMemory::new(root);
            let told = walk_planned(root, &base, &memory, plan).unwrap();
            assert_eq!(walk_log::take_reads(root).len(), 48);
            let next = if again { vec![later] } else { Vec::new() };
            for reads in [next, Vec::new()] {
                assert_eq!(walk_planned(root, &base, &memory, plan).unwrap(), told);
                assert_eq!(walk_log::take_reads(root), reads, "{plan:?}");
            }
        }
    }

    /// A file that goes between its stat and its read refuses the plan by name:
    /// the walk does not guess that it was deleted. What was read before it is
    /// remembered.
    #[test]
    fn a_file_deleted_after_its_stat_ends_a_batched_walk_and_is_named() {
        for plan in [IN_BATCHES, ALL_AT_ONCE] {
            let (root, base) = wide_tree();
            let root = root.path();
            let mut order = in_walk_order(root);
            order.retain(|rel| !is_large(rel));
            let (first, gone) = ends_of_first_batch(root);
            let at = order.iter().position(|rel| *rel == gone).unwrap();
            let path = root.join(&gone);
            walk_log::on_read(&root.join(first), move || {
                std::fs::remove_file(&path).unwrap();
            });

            let memory = DigestMemory::new(root);
            let err = walk_planned(root, &base, &memory, plan)
                .expect_err("a file that is gone must refuse the plan");
            assert!(err.to_string().contains(&gone), "{err}");
            assert_eq!(walk_log::take_reads_in_order(root), order[..=at]);

            walk_planned(root, &base, &memory, plan).unwrap();
            let read = walk_log::take_reads_in_order(root);
            assert_eq!(read, order[at + 1..], "{plan:?}");
        }
    }

    /// A file that changes between its stat and its read is judged by the bytes
    /// that were read, their number included.
    #[test]
    fn a_file_is_measured_by_the_bytes_that_were_read() {
        let large = MAX_SHARED_FILE_BYTES + 1;
        for plan in PLANS {
            let (root, base) = wide_tree();
            let root = root.path();
            let order = in_walk_order(root);
            let find = |name: &str| order.iter().find(|rel| rel.ends_with(name)).unwrap();
            // One the base knows, one it does not.
            let grown = [find("note00.md"), find("note11.md")];
            for rel in grown {
                let path = root.join(rel);
                walk_log::on_read(&path.clone(), move || {
                    let file = std::fs::File::options().write(true).open(&path).unwrap();
                    file.set_len(large).unwrap();
                });
            }
            let undone = find("note04.md");
            write(root, undone, b"a longer text");
            let path = root.join(undone);
            walk_log::on_read(&path.clone(), move || {
                std::fs::write(&path, b"note 04").unwrap()
            });

            let found = walk_planned(root, &base, &DigestMemory::new(root), plan).unwrap();
            for rel in grown {
                let skipped = (rel.clone(), large);
                assert!(found.skipped_large.contains(&skipped), "{rel}, {plan:?}");
            }
            for rel in grown.into_iter().chain([undone]) {
                let change = found.changes.iter().find(|c| c.path() == rel);
                assert_eq!(change, None, "{plan:?}");
            }
        }
    }
}

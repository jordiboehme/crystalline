//! What the last walks of a working tree read of each file: the digest of its
//! bytes under the file's stat, so the next report hashes only what moved.
//!
//! In memory only, one per domain, kept by the engine and handed to the walks
//! through [`crate::walk::WalkContext`]. The first walk after a start reads
//! every file.
//!
//! A stat can miss a rewrite, so an answer from here may be stale. That is
//! why every walk says which kind it is ([`Digests`]): a report may be told
//! from memory, and whatever decides or writes reads every file. The second
//! kind also refreshes the memory, so an entry that went wrong is right again
//! after the next share, preview or discard.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use crystalline_core::file_stat::StatKey;

/// A file changed this shortly before a walk is not remembered: a second write
/// within the filesystem's time granularity would leave its times as they are.
/// Two seconds covers the coarsest one in use, FAT's.
const SETTLE: Duration = Duration::from_secs(2);

/// Where a walk takes the digest of a file from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Digests {
    /// Every file is read. For everything that writes or decides: a share and
    /// its preview, a pull, a discard, a withdrawal, a resolve, the review
    /// switch, the team marker, an automation run's lease.
    Exact,
    /// A file whose stat did not move keeps the digest read last time. For a
    /// report, a count or a nudge. Without a memory at hand every file is
    /// read.
    Remembered,
}

#[derive(Debug, Clone)]
struct Entry {
    stat: StatKey,
    sha256: Arc<str>,
    /// The walk that read it.
    walk: u64,
}

type Files = HashMap<Arc<str>, Entry>;

/// The digests of one working tree. Shared by the walks of the tree, which may
/// run at the same time: each reads from the state it started with and adds
/// what it read itself when it ends. The lock is held only to take that state
/// and to add to it, and only by walks, so never on a runtime thread.
#[derive(Debug)]
pub struct DigestMemory {
    root: PathBuf,
    walks: AtomicU64,
    files: Mutex<Arc<Files>>,
}

impl DigestMemory {
    /// An empty memory of the tree at `root`.
    pub fn new(root: &Path) -> DigestMemory {
        DigestMemory {
            root: root.to_path_buf(),
            walks: AtomicU64::new(0),
            files: Mutex::default(),
        }
    }

    /// Whether this is the memory of the tree at `root`. A share of a
    /// reviewing domain walks a staged copy, which must neither read nor
    /// replace what is known about the folder.
    pub fn is_of(&self, root: &Path) -> bool {
        self.root == root
    }

    /// Test seam: remembers `sha256` for `rel` under the stat the file has
    /// now, as if a walk had read those bytes: a rewrite the stat did not
    /// show.
    #[cfg(any(test, feature = "testing"))]
    pub fn plant(&self, rel: &str, sha256: &str) {
        let meta = std::fs::symlink_metadata(self.root.join(rel)).expect("the file is there");
        let entry = Entry {
            stat: StatKey::of(&meta),
            sha256: sha256.into(),
            walk: self.walks.load(Ordering::Relaxed),
        };
        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::make_mut(&mut files).insert(rel.into(), entry);
    }
}

/// One walk's use of a [`DigestMemory`].
pub(crate) struct Recall<'a> {
    memory: &'a DigestMemory,
    digests: Digests,
    walk: u64,
    started: SystemTime,
    known: Arc<Files>,
    /// The known files this walk came across, whether or not they take part.
    present: HashSet<Arc<str>>,
    /// What this walk read, `None` for a file that must not be remembered.
    learned: HashMap<Arc<str>, Option<Entry>>,
}

impl<'a> Recall<'a> {
    pub(crate) fn begin(memory: &'a DigestMemory, digests: Digests) -> Recall<'a> {
        let known = memory
            .files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Recall {
            memory,
            digests,
            walk: memory.walks.fetch_add(1, Ordering::Relaxed) + 1,
            started: SystemTime::now(),
            present: HashSet::with_capacity(known.len()),
            known,
            learned: HashMap::new(),
        }
    }

    /// The walk came across `rel`. Said of every file, also of one that takes
    /// no part in this walk, so two walks that leave out different files do
    /// not make each other forget them.
    pub(crate) fn on_disk(&mut self, rel: &str) {
        if let Some((rel, _)) = self.known.get_key_value(rel) {
            self.present.insert(rel.clone());
        }
    }

    /// The digest remembered for `rel`, when this walk may use one and the
    /// file still looks as it did.
    pub(crate) fn digest(&self, rel: &str, stat: &StatKey) -> Option<String> {
        if self.digests == Digests::Exact {
            return None;
        }
        self.known
            .get(rel)
            .filter(|entry| entry.stat == *stat)
            .map(|entry| entry.sha256.to_string())
    }

    /// This walk read `rel`, whose stat was `stat` before the read.
    pub(crate) fn learn(&mut self, rel: &str, stat: StatKey, sha256: &str) {
        let settled = stat.modified().is_some_and(|modified| {
            self.started
                .duration_since(modified)
                .is_ok_and(|age| age > SETTLE)
        });
        let entry = settled.then(|| Entry {
            stat,
            sha256: sha256.into(),
            walk: self.walk,
        });
        self.learned.insert(rel.into(), entry);
    }

    /// Adds what this walk read to the memory. Only a `complete` walk also
    /// drops the files it did not come across: one that failed saw a part of
    /// the tree.
    ///
    /// What a later walk has read meanwhile stays: this one may have read the
    /// file before it changed.
    pub(crate) fn finish(self, complete: bool) {
        let gone: Vec<Arc<str>> = if complete && self.present.len() < self.known.len() {
            self.known
                .keys()
                .filter(|rel| !self.present.contains(*rel))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        // Let go before the write below, which copies the map while somebody
        // else still reads from it.
        drop((self.known, self.present));
        if self.learned.is_empty() && gone.is_empty() {
            return;
        }
        let mut files = self
            .memory
            .files
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let files = Arc::make_mut(&mut files);
        let gone = gone.into_iter().map(|rel| (rel, None));
        for (rel, entry) in self.learned.into_iter().chain(gone) {
            if files.get(&rel).is_some_and(|known| known.walk > self.walk) {
                continue;
            }
            match entry {
                Some(entry) => files.insert(rel, entry),
                None => files.remove(&rel),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> (tempfile::TempDir, DigestMemory, StatKey) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.md");
        std::fs::write(&path, "alpha").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        let stat = StatKey::of(&std::fs::symlink_metadata(&path).unwrap());
        let memory = DigestMemory::new(dir.path());
        (dir, memory, stat)
    }

    fn remembered(memory: &DigestMemory, stat: &StatKey) -> Option<String> {
        Recall::begin(memory, Digests::Remembered).digest("a.md", stat)
    }

    /// Two walks at once, the older one ending last: what the newer one read
    /// stays.
    #[test]
    fn a_walk_that_ends_late_does_not_undo_a_newer_one() {
        let (_dir, memory, stat) = tree();
        let mut older = Recall::begin(&memory, Digests::Remembered);
        let mut newer = Recall::begin(&memory, Digests::Exact);
        older.learn("a.md", stat, "old");
        newer.learn("a.md", stat, "new");
        newer.finish(true);
        assert_eq!(remembered(&memory, &stat).as_deref(), Some("new"));
        older.finish(true);
        assert_eq!(remembered(&memory, &stat).as_deref(), Some("new"));
    }

    /// Nor does it drop a file that the newer walk was the first to see.
    #[test]
    fn a_file_is_forgotten_only_by_a_complete_walk_that_missed_it() {
        let (_dir, memory, stat) = tree();
        memory.plant("a.md", "digest");
        Recall::begin(&memory, Digests::Remembered).finish(false);
        assert!(remembered(&memory, &stat).is_some(), "a failed walk");

        let older = Recall::begin(&memory, Digests::Remembered);
        let mut newer = Recall::begin(&memory, Digests::Exact);
        newer.on_disk("a.md");
        newer.learn("a.md", stat, "digest");
        newer.finish(true);
        older.finish(true);
        assert!(remembered(&memory, &stat).is_some(), "an older walk");

        Recall::begin(&memory, Digests::Remembered).finish(true);
        assert_eq!(remembered(&memory, &stat), None);
    }

    #[test]
    fn a_file_changed_just_now_is_not_remembered() {
        let (dir, memory, _) = tree();
        memory.plant("a.md", "digest");
        std::fs::write(dir.path().join("a.md"), "bravo").unwrap();
        let stat = StatKey::of(&std::fs::symlink_metadata(dir.path().join("a.md")).unwrap());
        let mut walk = Recall::begin(&memory, Digests::Remembered);
        walk.on_disk("a.md");
        walk.learn("a.md", stat, "digest of bravo");
        walk.finish(true);
        assert_eq!(remembered(&memory, &stat), None);
    }
}

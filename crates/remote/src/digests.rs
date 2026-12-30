//! What the last walks of a working tree read of each file: the digest of its
//! bytes under the file's stat, so the next report hashes only what moved.
//!
//! In memory only, one per domain, kept by the engine and handed to the walks
//! through [`crate::walk::WalkContext`].
//!
//! So that the first report after a start does not read every file, the engine
//! may hand over what the index recorded of them ([`Seed`]). A report that
//! knows nothing about a file takes the digest of its seed when the size and
//! the modification time in whole seconds agree, and remembers it under the
//! full stat from then on. The sync decides by the same size and the same whole
//! seconds whether it reads a file, so what a seed can miss (a second write of
//! the same length within one second) the sync misses too. A seed counts less
//! than anything a walk read, and all of them go once a walk has seen the whole
//! tree.
//!
//! A stat can miss a rewrite, so an answer from here may be stale. That is
//! why every walk says which kind it is ([`Digests`]): a report may be told
//! from memory, and whatever decides or writes reads every file. The second
//! kind also refreshes the memory, so an entry that went wrong is right again
//! after the next share, preview or discard.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    /// A file whose stat did not move keeps the digest read last time, or the
    /// one of its [`Seed`]. For a report, a count or a nudge. Without a memory
    /// at hand every file is read.
    Remembered,
}

#[derive(Debug, Clone)]
struct Entry {
    stat: StatKey,
    sha256: Arc<str>,
    /// The walk that read it, [`FROM_SEED`] for a digest nobody has read here.
    walk: u64,
}

/// The walk of an entry taken from a seed: before every real one, so whatever
/// a walk read replaces it, also when that walk is the older one.
const FROM_SEED: u64 = 0;

type Files = HashMap<Arc<str>, Entry>;

/// What the index recorded of one file, and what it takes for a file to be
/// that one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seed {
    /// The length of the file.
    pub size: u64,
    /// Its modification time in whole seconds since the epoch. 0 stands for
    /// "not known" in the index, so a seed that says 0 is never used.
    pub modified: i64,
    /// The lowercase hex SHA-256 of its bytes as they are on disk.
    pub sha256: Arc<str>,
}

impl Seed {
    fn describes(&self, stat: &StatKey) -> bool {
        let seconds = stat
            .modified()
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .and_then(|since| i64::try_from(since.as_secs()).ok());
        self.modified > 0 && seconds == Some(self.modified) && self.size == stat.size()
    }
}

/// Seeds by the path a walk of the tree gives the file: relative to the root
/// of the tree, with forward slashes, in the letter case it has on disk.
pub type Seeds = HashMap<String, Seed>;

#[derive(Debug, Default)]
struct Known {
    files: Arc<Files>,
    seeds: Arc<Seeds>,
}

/// The digests of one working tree. Shared by the walks of the tree, which may
/// run at the same time: each reads from the state it started with and adds
/// what it read itself when it ends. The lock is held only to take that state
/// and to add to it, by walks, so not on a runtime thread, and once to hand
/// the seeds over.
#[derive(Debug)]
pub struct DigestMemory {
    root: PathBuf,
    walks: AtomicU64,
    known: Mutex<Known>,
    /// Seeds were handed over, or a walk has seen the whole tree, after which
    /// no seed has anything to add. Changed under the lock of `known`, and
    /// beside it so that a report asks without waiting for a walk that ends.
    seeded: AtomicBool,
    /// Held while seeds are read, so a report that comes meanwhile waits for
    /// them instead of reading the files.
    seeding: tokio::sync::Mutex<()>,
}

impl DigestMemory {
    /// An empty memory of the tree at `root`.
    pub fn new(root: &Path) -> DigestMemory {
        DigestMemory {
            root: root.to_path_buf(),
            walks: AtomicU64::new(0),
            known: Mutex::default(),
            seeded: AtomicBool::new(false),
            seeding: tokio::sync::Mutex::default(),
        }
    }

    /// Takes the seeds `read` finds, unless this memory has some or a walk has
    /// seen the whole tree already: then `read` is not run at all. With `None`
    /// nothing is known yet and the next report asks again.
    ///
    /// To be awaited before a walk of [`Digests::Remembered`]. A walk of
    /// [`Digests::Exact`] uses no seed and needs none.
    pub async fn seeded_from(&self, read: impl Future<Output = Option<Seeds>>) {
        if self.seeded.load(Ordering::Acquire) {
            return;
        }
        let _one_at_a_time = self.seeding.lock().await;
        if self.seeded.load(Ordering::Acquire) {
            return;
        }
        let Some(seeds) = read.await else { return };
        let mut known = self.lock();
        // A walk may have ended while the seeds were read.
        if !self.seeded.swap(true, Ordering::AcqRel) {
            known.seeds = Arc::new(seeds);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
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
        Arc::make_mut(&mut self.lock().files).insert(rel.into(), entry);
    }
}

/// One walk's use of a [`DigestMemory`].
pub(crate) struct Recall<'a> {
    memory: &'a DigestMemory,
    digests: Digests,
    walk: u64,
    started: SystemTime,
    known: Arc<Files>,
    seeds: Arc<Seeds>,
    /// The known files this walk came across, whether or not they take part.
    present: HashSet<Arc<str>>,
    /// What this walk read, `None` for a file that must not be remembered.
    learned: HashMap<Arc<str>, Option<Entry>>,
    /// What this walk took from a seed.
    adopted: Files,
}

impl<'a> Recall<'a> {
    pub(crate) fn begin(memory: &'a DigestMemory, digests: Digests) -> Recall<'a> {
        let (known, seeds) = {
            let known = memory.lock();
            (known.files.clone(), known.seeds.clone())
        };
        Recall {
            memory,
            digests,
            walk: memory.walks.fetch_add(1, Ordering::Relaxed) + 1,
            started: SystemTime::now(),
            present: HashSet::with_capacity(known.len()),
            known,
            seeds,
            learned: HashMap::new(),
            adopted: HashMap::new(),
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
    /// file still looks as it did. The seed of a file is asked only while
    /// nothing is remembered of it.
    pub(crate) fn digest(&mut self, rel: &str, stat: &StatKey) -> Option<String> {
        if self.digests == Digests::Exact {
            return None;
        }
        if let Some(entry) = self.known.get(rel) {
            return (entry.stat == *stat).then(|| entry.sha256.to_string());
        }
        let seed = self.seeds.get(rel).filter(|seed| seed.describes(stat))?;
        if !self.settled(stat) {
            return None;
        }
        let entry = Entry {
            stat: *stat,
            sha256: seed.sha256.clone(),
            walk: FROM_SEED,
        };
        self.adopted.insert(rel.into(), entry);
        Some(seed.sha256.to_string())
    }

    /// Whether the file was left alone for long enough before this walk that
    /// its stat tells it from the next write.
    fn settled(&self, stat: &StatKey) -> bool {
        stat.modified().is_some_and(|modified| {
            self.started
                .duration_since(modified)
                .is_ok_and(|age| age > SETTLE)
        })
    }

    /// This walk read `rel`, whose stat was `stat` before the read.
    pub(crate) fn learn(&mut self, rel: &str, stat: StatKey, sha256: &str) {
        let entry = self.settled(&stat).then(|| Entry {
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
    /// file before it changed. What came from a seed is added only where
    /// nothing else is known, and the seed of a file that was read is dropped,
    /// all of them after a complete walk.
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
        drop((self.known, self.seeds, self.present));
        let mut known = self.memory.lock();
        if complete {
            self.memory.seeded.store(true, Ordering::Release);
            known.seeds = Arc::default();
        } else if !known.seeds.is_empty() && !self.learned.is_empty() {
            let seeds = Arc::make_mut(&mut known.seeds);
            for rel in self.learned.keys() {
                seeds.remove(&**rel);
            }
        }
        if self.learned.is_empty() && self.adopted.is_empty() && gone.is_empty() {
            return;
        }
        let files = Arc::make_mut(&mut known.files);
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
        for (rel, entry) in self.adopted {
            files.entry(rel).or_insert(entry);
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

    fn seconds(stat: &StatKey) -> i64 {
        let since = stat.modified().unwrap().duration_since(UNIX_EPOCH).unwrap();
        since.as_secs() as i64
    }

    fn seed(size: u64, modified: i64, sha256: &str) -> Option<Seeds> {
        let sha256 = sha256.into();
        let seed = Seed {
            size,
            modified,
            sha256,
        };
        Some(HashMap::from([("a.md".to_string(), seed)]))
    }

    #[tokio::test]
    async fn a_seed_answers_only_for_its_size_and_its_second() {
        let (_dir, memory, stat) = tree();
        let at = seconds(&stat);
        for (size, modified) in [(4, at), (5, at - 1), (5, at + 1), (5, 0)] {
            let memory = DigestMemory::new(&memory.root);
            memory
                .seeded_from(async { seed(size, modified, "seeded") })
                .await;
            assert_eq!(remembered(&memory, &stat), None, "{size} {modified}");
        }
        memory.seeded_from(async { seed(5, at, "seeded") }).await;
        assert_eq!(remembered(&memory, &stat).as_deref(), Some("seeded"));
        assert_eq!(
            Recall::begin(&memory, Digests::Exact).digest("a.md", &stat),
            None,
            "an exact walk asks no seed"
        );
    }

    /// A seed whose time is the current second may describe the first of two
    /// writes, so it waits like everything else that was written just now.
    #[tokio::test]
    async fn a_seed_of_a_file_changed_just_now_is_not_used() {
        let (dir, memory, _) = tree();
        std::fs::write(dir.path().join("a.md"), "bravo").unwrap();
        let stat = StatKey::of(&std::fs::symlink_metadata(dir.path().join("a.md")).unwrap());
        memory
            .seeded_from(async { seed(5, seconds(&stat), "seeded") })
            .await;
        assert_eq!(remembered(&memory, &stat), None);
    }

    /// What a seed said is kept under the full stat, and the seeds are gone.
    #[tokio::test]
    async fn a_seed_is_remembered_and_dropped_by_a_complete_walk() {
        let (_dir, memory, stat) = tree();
        memory
            .seeded_from(async { seed(5, seconds(&stat), "seeded") })
            .await;
        let mut walk = Recall::begin(&memory, Digests::Remembered);
        walk.on_disk("a.md");
        assert!(walk.digest("a.md", &stat).is_some());
        walk.finish(true);
        assert!(memory.lock().seeds.is_empty());
        assert_eq!(remembered(&memory, &stat).as_deref(), Some("seeded"));
        memory
            .seeded_from(async { panic!("the tree is known, nobody asks the index") })
            .await;
    }

    /// Whatever a walk read of a file counts more than its seed: whichever of
    /// two walks ends first, whichever began first, and when the walk failed.
    #[tokio::test]
    async fn a_seed_never_survives_a_read_that_says_otherwise() {
        for (reader_first, ends_first, complete) in [
            (true, true, true),
            (true, true, false),
            (true, false, true),
            (true, false, false),
            (false, true, true),
            (false, true, false),
            (false, false, true),
            (false, false, false),
        ] {
            let (_dir, memory, stat) = tree();
            memory
                .seeded_from(async { seed(5, seconds(&stat), "seeded") })
                .await;
            let begin = |digests| {
                let mut walk = Recall::begin(&memory, digests);
                walk.on_disk("a.md");
                walk
            };
            let (mut read, mut told);
            if reader_first {
                read = begin(Digests::Exact);
                told = begin(Digests::Remembered);
            } else {
                told = begin(Digests::Remembered);
                read = begin(Digests::Exact);
            }
            assert_eq!(told.digest("a.md", &stat).as_deref(), Some("seeded"));
            read.learn("a.md", stat, "read");
            if ends_first {
                read.finish(complete);
                told.finish(true);
            } else {
                told.finish(true);
                read.finish(complete);
            }
            assert_eq!(
                remembered(&memory, &stat).as_deref(),
                Some("read"),
                "{reader_first} {ends_first} {complete}"
            );
        }
    }

    /// Also when what was read is itself too fresh to be remembered.
    #[tokio::test]
    async fn a_failed_walk_drops_the_seeds_of_the_files_it_read() {
        let (_dir, memory, stat) = tree();
        memory
            .seeded_from(async { seed(5, seconds(&stat), "seeded") })
            .await;
        let mut walk = Recall::begin(&memory, Digests::Exact);
        walk.started = stat.modified().unwrap();
        walk.learn("a.md", stat, "read");
        walk.finish(false);
        assert_eq!(remembered(&memory, &stat), None);
    }

    /// Nothing found is asked again, and two reports at once ask once.
    #[tokio::test]
    async fn seeds_are_read_once_and_a_miss_is_asked_again() {
        let (_dir, memory, stat) = tree();
        memory.seeded_from(async { None }).await;
        assert_eq!(remembered(&memory, &stat), None);
        let asked = AtomicU64::new(0);
        let read = || async {
            asked.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            seed(5, seconds(&stat), "seeded")
        };
        tokio::join!(memory.seeded_from(read()), memory.seeded_from(read()));
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        assert!(remembered(&memory, &stat).is_some());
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

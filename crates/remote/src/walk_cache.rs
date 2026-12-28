//! What the last reporting walk saw of each file: its size, its times and the
//! digest of its bytes, so the next report hashes only what moved.
//!
//! Kept beside the origin state in `walk-cache.json`, apart from it on
//! purpose: it describes this machine's working tree and nothing upstream, it
//! is safe to delete at any time, and a build that does not know it ignores
//! it. Only reports read it. Share, pull and discard hash every file, so a
//! change the times do not show can make a count stale but cannot make a write
//! skip it.

use std::collections::BTreeMap;
use std::fs::Metadata;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "walk-cache.json";
const VERSION: u32 = 1;

/// A file changed this shortly before a walk is not remembered: a second write
/// within the filesystem's time granularity would leave its times as they are.
/// Two seconds covers the coarsest one in use, FAT's.
const SETTLE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stat {
    size: u64,
    /// Modification time, nanoseconds since the epoch.
    modified: u64,
    /// Inode and change time where the platform has them, zero elsewhere. They
    /// catch a rewrite that puts the modification time back.
    inode: u64,
    changed: i64,
}

impl Stat {
    fn of(meta: &Metadata) -> Option<Stat> {
        let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        #[cfg(unix)]
        let (inode, changed) = {
            use std::os::unix::fs::MetadataExt;
            let changed = meta
                .ctime()
                .saturating_mul(1_000_000_000)
                .saturating_add(meta.ctime_nsec());
            (meta.ino(), changed)
        };
        #[cfg(not(unix))]
        let (inode, changed) = (0, 0);
        Some(Stat {
            size: meta.len(),
            modified: u64::try_from(modified.as_nanos()).ok()?,
            inode,
            changed,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    stat: Stat,
    sha256: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    version: u32,
    /// The domain root the entries were read from.
    root: String,
    files: BTreeMap<String, Entry>,
}

/// One walk's view of the cache: what the last one left, and what this one
/// will leave.
pub(crate) struct WalkCache {
    root: String,
    last: BTreeMap<String, Entry>,
    next: BTreeMap<String, Entry>,
    started: SystemTime,
}

impl WalkCache {
    /// The cache under `state_dir` for the tree at `root`. Anything that
    /// cannot be read, or was written for another root, is an empty cache.
    pub(crate) fn load(state_dir: &Path, root: &Path) -> WalkCache {
        let root = root.to_string_lossy().into_owned();
        let last = std::fs::read(state_dir.join(FILE_NAME))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Stored>(&bytes).ok())
            .filter(|stored| stored.version == VERSION && stored.root == root)
            .map(|stored| stored.files)
            .unwrap_or_default();
        WalkCache {
            root,
            last,
            next: BTreeMap::new(),
            started: SystemTime::now(),
        }
    }

    /// The digest remembered for `rel`, if the file still looks as it did.
    pub(crate) fn digest(&mut self, rel: &str, meta: &Metadata) -> Option<String> {
        let entry = self.last.get(rel)?;
        if Stat::of(meta)? != entry.stat {
            return None;
        }
        let sha256 = entry.sha256.clone();
        self.next.insert(rel.to_string(), entry.clone());
        Some(sha256)
    }

    /// Remembers the digest just read for `rel`, unless it changed too
    /// recently to be told apart from a later write.
    pub(crate) fn remember(&mut self, rel: &str, meta: &Metadata, sha256: &str) {
        let settled = meta.modified().ok().is_some_and(|modified| {
            self.started
                .duration_since(modified)
                .is_ok_and(|age| age > SETTLE)
        });
        if let (true, Some(stat)) = (settled, Stat::of(meta)) {
            let sha256 = sha256.to_string();
            self.next.insert(rel.to_string(), Entry { stat, sha256 });
        }
    }

    /// Writes what this walk saw, when it differs from what it started with.
    /// A failure costs the next walk its shortcut and nothing else.
    pub(crate) fn save(self, state_dir: &Path) {
        if self.next == self.last || !state_dir.is_dir() {
            return;
        }
        let stored = Stored {
            version: VERSION,
            root: self.root,
            files: self.next,
        };
        let Ok(json) = serde_json::to_vec(&stored) else {
            return;
        };
        // A name of its own: two reports may walk one domain at once.
        static SAVES: AtomicU64 = AtomicU64::new(0);
        let tmp = state_dir.join(format!(
            "{FILE_NAME}.tmp.{}.{}",
            std::process::id(),
            SAVES.fetch_add(1, Ordering::Relaxed)
        ));
        let written = std::fs::write(&tmp, json)
            .and_then(|()| std::fs::rename(&tmp, state_dir.join(FILE_NAME)));
        if let Err(e) = written {
            tracing::debug!("the walk cache was not saved: {e}");
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

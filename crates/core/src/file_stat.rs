//! What tells one version of a file from the next without reading it.

use std::fs::Metadata;
use std::time::SystemTime;

/// The length and the full-precision modification time, and on Unix the inode
/// (a write through a temp file and a rename gets a new one) and the change
/// time (any write or `touch` moves it, and it cannot be set back).
///
/// Whoever remembers something about a file's content remembers it under this
/// key, and reads the file again once the key differs. A rewrite that leaves
/// all of it as it was goes unseen, so a key answers what a report says and
/// never what a write does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatKey {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
}

impl StatKey {
    /// The key of a file with this metadata.
    ///
    /// On Windows a directory walk hands out what the folder's listing says,
    /// which can be behind the file itself. A caller that has to be sure asks
    /// for the file's own metadata there.
    pub fn of(meta: &Metadata) -> StatKey {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        StatKey {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            ctime: (meta.ctime(), meta.ctime_nsec()),
        }
    }

    /// The length of the file in bytes.
    pub fn size(&self) -> u64 {
        self.len
    }

    /// When the file was last modified, where the platform says so.
    pub fn modified(&self) -> Option<SystemTime> {
        self.modified
    }
}

//! Test builds only: a test process never touches the Crystalline of the
//! person who runs it.
//!
//! [`super::config_dir`] and [`super::state_dir`] pass their answer through
//! [`isolate`]. In a test binary an answer outside the temporary folders is
//! replaced by one under a fresh folder of this process, so a test that set
//! no folder of its own reads and writes nothing of the user's. A test that
//! did set one gets it unchanged.
//!
//! Compiled under `cfg(test)` or the `testing` feature only, so none of it
//! is in a release build. A built `crystalline` program that carries the
//! feature through a test build's feature unification is left alone: only a
//! test binary, which cargo puts in a `deps` folder, is redirected. A test
//! that starts such a program sets the program's folders itself.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// `dir`, the config or state folder (`kind`), or its stand-in when a test
/// binary resolved one outside the temporary folders.
pub(super) fn isolate(kind: &str, dir: PathBuf) -> PathBuf {
    if !runs_as_test_binary() || is_temporary(&dir) {
        return dir;
    }
    stand_in_root().join(kind).join(super::APP)
}

/// This process's own folder, emptied first: process ids come around again.
/// Kept short, because the daemon's socket path lies under the state folder.
fn stand_in_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::env::temp_dir().join(format!("ct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    })
}

/// Whether this process is a test binary, `target/<profile>/deps/<name>`.
fn runs_as_test_binary() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        exe.parent()
            .is_some_and(|dir| dir.file_name().is_some_and(|name| name == "deps"))
    })
}

/// Whether `dir` lies in the system's temporary folder. The fixed unix roots
/// count too, for a test that points `TMPDIR` somewhere else.
fn is_temporary(dir: &Path) -> bool {
    let mut roots = vec![std::env::temp_dir()];
    if cfg!(unix) {
        roots.extend(
            [
                "/tmp",
                "/private/tmp",
                "/var/folders",
                "/private/var/folders",
            ]
            .map(PathBuf::from),
        );
    }
    roots
        .iter()
        .any(|root| crate::path::lies_within(dir, root, cfg!(windows)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_of_the_user_is_replaced_by_a_temporary_one() {
        let real = PathBuf::from("/home/a/.local/state/crystalline");
        let got = isolate("state", real.clone());
        assert_ne!(got, real);
        assert!(is_temporary(&got), "{}", got.display());
        assert!(got.ends_with("state/crystalline"), "{}", got.display());
        assert_ne!(isolate("config", real), got);
    }

    #[test]
    fn a_temporary_folder_of_the_test_is_kept() {
        let own = std::env::temp_dir().join("x").join("crystalline");
        assert_eq!(isolate("state", own.clone()), own);
    }

    #[test]
    fn the_resolved_folders_are_temporary() {
        for dir in [crate::config::config_dir(), crate::config::state_dir()] {
            let dir = dir.unwrap();
            assert!(is_temporary(&dir), "{}", dir.display());
        }
    }
}

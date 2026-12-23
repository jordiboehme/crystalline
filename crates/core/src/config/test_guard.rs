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
//! that starts such a program sets the program's folders itself. Doctests
//! and examples do not run from `deps` either, so one that needs a config or
//! state folder sets it itself too.
//!
//! The folder is `ct-<pid>-<n>` in the temporary folder. A process that
//! makes one removes those of the same user that are older than a day.
//! `ct-<pid>` folders an earlier version of this guard left may stay.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

/// How long a stand-in folder stays before a later process removes it.
const KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// `dir`, the config or state folder (`kind`), or its stand-in when a test
/// binary resolved one outside the temporary folders.
pub(super) fn isolate(kind: &str, dir: PathBuf) -> PathBuf {
    if !runs_as_test_binary() || is_temporary(&dir) {
        return dir;
    }
    stand_in_root().join(kind).join(super::APP)
}

/// This process's own folder. Kept short, because the daemon's socket path
/// lies under the state folder and macOS allows it 103 bytes: with a
/// `TMPDIR` of 49 the path is at most 92.
fn stand_in_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let temp = std::env::temp_dir();
        let root = make_root(&temp, std::process::id());
        remove_old_roots(&temp, &root, SystemTime::now());
        root
    })
}

/// A folder under `temp` that did not exist before, so nothing of an earlier
/// process with the same id is read and nothing is deleted to get it.
fn make_root(temp: &Path, pid: u32) -> PathBuf {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    let mut taken = None;
    for n in 0..1000 {
        let root = temp.join(format!("ct-{pid}-{n}"));
        match builder.create(&root) {
            Ok(()) => return root,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => taken = Some(e),
            Err(e) => panic!(
                "the test guard cannot make the folder {} that stands in for the user's: {e}",
                root.display()
            ),
        }
    }
    panic!(
        "the test guard found no free folder ct-{pid}-<n> in {}: {taken:?}",
        temp.display()
    );
}

/// Remove the stand-in folders in `temp` that are older than [`KEPT`], belong
/// to the owner of `own` and hold only what this guard puts in one. A link is
/// never followed and an error leaves the folder where it is.
fn remove_old_roots(temp: &Path, own: &Path, now: SystemTime) {
    let (Ok(mine), Ok(entries)) = (std::fs::symlink_metadata(own), std::fs::read_dir(temp)) else {
        return;
    };
    for entry in entries.flatten() {
        if !is_root_name(&entry.file_name()) || entry.path() == own {
            continue;
        }
        // Of the entry itself: a link is no folder here.
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age > KEPT);
        if meta.is_dir() && same_owner(&meta, &mine) && old && holds_only_kinds(&entry.path()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether everything in `root` is a real folder named after a kind this
/// guard stands in for, so another program's folder of the same name is left
/// alone. An empty one counts; one that cannot be read does not.
fn holds_only_kinds(root: &Path) -> bool {
    let Ok(mut entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.all(|entry| {
        entry.is_ok_and(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && ["config", "state", "roaming"]
                    .iter()
                    .any(|name| entry.file_name() == *name)
        })
    })
}

/// Whether `name` is `ct-<number>-<number>`.
fn is_root_name(name: &std::ffi::OsStr) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.to_str()
        .and_then(|name| name.strip_prefix("ct-"))
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(pid, n)| number(pid) && number(n))
}

#[cfg(unix)]
fn same_owner(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.uid() == b.uid()
}

/// The temporary folder is the user's own on Windows.
#[cfg(not(unix))]
fn same_owner(_: &std::fs::Metadata, _: &std::fs::Metadata) -> bool {
    true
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
        assert_ne!(
            got, real,
            "the guard takes a test binary to be one in a `deps` folder; \
             a cargo change of that layout breaks it"
        );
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
    fn a_folder_that_is_there_is_neither_used_nor_emptied() {
        let temp = tempfile::tempdir().unwrap();
        let earlier = temp.path().join("ct-7-0");
        std::fs::create_dir(&earlier).unwrap();
        std::fs::write(earlier.join("left"), "x").unwrap();

        let root = make_root(temp.path(), 7);
        assert_eq!(root, temp.path().join("ct-7-1"));
        assert!(earlier.join("left").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&root).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    #[should_panic(expected = "the test guard cannot make the folder")]
    fn a_folder_that_cannot_be_made_stops_the_test() {
        let temp = tempfile::tempdir().unwrap();
        make_root(&temp.path().join("absent"), 7);
    }

    #[test]
    fn only_old_stand_in_folders_are_removed() {
        let temp = tempfile::tempdir().unwrap();
        let at = |name: &str| temp.path().join(name);
        for name in ["ct-1-0", "ct-2-0", "ct-3", "ct-a-0", "other-1-0"] {
            std::fs::create_dir_all(at(name).join("state")).unwrap();
        }
        std::fs::write(at("ct-4-0"), "a file").unwrap();
        let own = at("ct-2-0");

        remove_old_roots(temp.path(), &own, SystemTime::now());
        assert!(at("ct-1-0").exists(), "a young folder stays");

        remove_old_roots(temp.path(), &own, SystemTime::now() + 2 * KEPT);
        assert!(!at("ct-1-0").exists());
        for name in ["ct-2-0", "ct-3", "ct-a-0", "other-1-0", "ct-4-0"] {
            assert!(at(name).exists(), "{name}");
        }
    }

    #[test]
    fn a_folder_of_another_program_with_such_a_name_stays() {
        let temp = tempfile::tempdir().unwrap();
        let at = |name: &str| temp.path().join(name);
        std::fs::create_dir_all(at("ct-8-0").join("state")).unwrap();
        std::fs::write(at("ct-8-0").join("notes.txt"), "x").unwrap();
        std::fs::create_dir_all(at("ct-8-1").join("data")).unwrap();
        std::fs::create_dir(at("ct-8-2")).unwrap();
        std::fs::write(at("ct-8-2").join("state"), "a file").unwrap();
        std::fs::create_dir_all(at("ct-9-0").join("state")).unwrap();
        for name in ["config", "state", "roaming"] {
            std::fs::create_dir_all(at("ct-9-1").join(name)).unwrap();
        }
        std::fs::create_dir(at("ct-9-2")).unwrap();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut kept = vec!["ct-8-0", "ct-8-1", "ct-8-2"];
        #[cfg(unix)]
        {
            std::fs::create_dir(at("ct-8-3")).unwrap();
            std::os::unix::fs::symlink(at("ct-9-0"), at("ct-8-3").join("state")).unwrap();
            kept.push("ct-8-3");
        }
        let own = make_root(temp.path(), 6);

        remove_old_roots(temp.path(), &own, SystemTime::now() + 2 * KEPT);
        for name in kept {
            assert!(at(name).exists(), "{name} must stay");
        }
        for name in ["ct-9-0", "ct-9-1", "ct-9-2"] {
            assert!(!at(name).exists(), "{name} must go");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_with_a_stand_in_name_is_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("kept"), "x").unwrap();
        let link = temp.path().join("ct-5-0");
        std::os::unix::fs::symlink(elsewhere.path(), &link).unwrap();
        let own = make_root(temp.path(), 6);

        remove_old_roots(temp.path(), &own, SystemTime::now() + 2 * KEPT);
        assert!(link.symlink_metadata().is_ok());
        assert!(elsewhere.path().join("kept").is_file());
    }

    #[test]
    fn the_resolved_folders_are_temporary() {
        for dir in [crate::config::config_dir(), crate::config::state_dir()] {
            let dir = dir.unwrap();
            assert!(is_temporary(&dir), "{}", dir.display());
        }
    }
}

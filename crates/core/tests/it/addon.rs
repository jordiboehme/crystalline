//! The GPU add-on's files on disk: the check, the install from a zip and the
//! removal. The zips here are small and hold byte strings, checked against a
//! table made for the test.

use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use crystalline_core::addon::{
    ADDON_VERSION, AddonError, AddonState, FileProblem, PinnedFile, addon_asset_name, addon_dir,
    addon_root, examine, examine_with, inspect, inspect_with, install_from_zip,
    install_from_zip_with, installed_from, note_same_files_with, pinned_files, remove,
    remove_other_versions,
};
use crystalline_core::update::Sha256Digest;
use zip::write::SimpleFileOptions;

const RUNTIME: &[u8] = b"the bytes of the runtime";
const PLUGIN: &[u8] = b"the bytes of the plugin, which are a few more";
const LICENSE: &[u8] = b"a licence text";

const FILES: [(&str, &[u8]); 3] = [
    ("onnxruntime.dll", RUNTIME),
    ("plugin.dll", PLUGIN),
    ("LICENSE.txt", LICENSE),
];

fn table() -> Vec<PinnedFile> {
    FILES
        .iter()
        .map(|(name, bytes)| PinnedFile {
            name,
            sha256: Sha256Digest::of(bytes),
            bytes: bytes.len() as u64,
        })
        .collect()
}

fn manifest(version: &str) -> Vec<u8> {
    format!(r#"{{"version": "{version}", "files": []}}"#).into_bytes()
}

/// A zip of `entries` as they are, with no manifest added.
fn raw_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// The good entries with those of `changes`: the same name replaces, a new
/// name comes on top.
fn zip_with(changes: &[(&str, &[u8])]) -> Vec<u8> {
    let manifest = manifest(ADDON_VERSION);
    let mut entries: Vec<(&str, &[u8])> = vec![("manifest.json", &manifest)];
    entries.extend(FILES);
    for change in changes {
        match entries.iter_mut().find(|entry| entry.0 == change.0) {
            Some(entry) => *entry = *change,
            None => entries.push(*change),
        }
    }
    raw_zip(&entries)
}

fn good_zip() -> Vec<u8> {
    zip_with(&[])
}

fn install(zip: &[u8], state: &Path) -> Result<PathBuf, AddonError> {
    install_from_zip_with(&table(), zip, state)
}

fn look(state: &Path) -> AddonState {
    inspect_with(&table(), state)
}

fn damaged(file: &str, problem: FileProblem) -> AddonState {
    AddonState::Damaged {
        file: file.to_string(),
        problem,
    }
}

/// Every path under `dir`, links not followed.
fn everything(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = walkdir(dir);
    found.sort();
    found
}

fn walkdir(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(next) = open.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.map(Result::unwrap) {
            let relative = entry.path().strip_prefix(dir).unwrap().to_owned();
            found.push(relative.to_str().unwrap().replace('\\', "/"));
            if entry.file_type().unwrap().is_dir() {
                open.push(entry.path());
            }
        }
    }
    found
}

/// The install of `zip` fails, leaves no add-on and no staging folder.
fn refused(zip: &[u8]) -> AddonError {
    let state = tempfile::tempdir().unwrap();
    let err = install(zip, state.path()).unwrap_err();
    assert_eq!(look(state.path()), AddonState::Absent, "{err}");
    let left = everything(&addon_root(state.path()));
    assert!(left.is_empty(), "{err} left {left:?}");
    err
}

#[test]
fn a_good_zip_installs_and_is_ready() {
    let state = tempfile::tempdir().unwrap();
    assert_eq!(look(state.path()), AddonState::Absent);
    assert_eq!(installed_from(state.path()), None);

    let zip = good_zip();
    let dir = install(&zip, state.path()).unwrap();
    assert_eq!(dir, addon_dir(state.path()));
    assert_eq!(
        dir,
        state.path().join("addons").join("gpu").join(ADDON_VERSION)
    );
    assert_eq!(look(state.path()), AddonState::Ready { dir: dir.clone() });
    assert_eq!(std::fs::read(dir.join("onnxruntime.dll")).unwrap(), RUNTIME);
    assert_eq!(installed_from(state.path()), Some(Sha256Digest::of(&zip)));
    assert_eq!(
        everything(&dir),
        [
            "LICENSE.txt",
            "installed-from",
            "onnxruntime.dll",
            "plugin.dll"
        ]
    );
}

#[test]
fn the_real_table_refuses_the_test_files() {
    let state = tempfile::tempdir().unwrap();
    assert_eq!(inspect(state.path()), AddonState::Absent);
    install_from_zip(&good_zip(), state.path()).unwrap_err();
    install(&good_zip(), state.path()).unwrap();
    assert!(matches!(inspect(state.path()), AddonState::Damaged { .. }));
}

#[test]
fn another_version_is_refused_and_writes_nothing() {
    let state = tempfile::tempdir().unwrap();
    let other = manifest("ort9.9.9-webgpu9.9.9");
    let err = install(&zip_with(&[("manifest.json", &other)]), state.path()).unwrap_err();
    assert!(
        matches!(&err, AddonError::OtherVersion { found } if found == "ort9.9.9-webgpu9.9.9"),
        "{err}"
    );
    assert!(everything(state.path()).is_empty());

    // Not even a ready folder makes it a success.
    install(&good_zip(), state.path()).unwrap();
    install(&zip_with(&[("manifest.json", &other)]), state.path()).unwrap_err();
}

#[test]
fn a_second_install_is_a_no_op() {
    let state = tempfile::tempdir().unwrap();
    let first = good_zip();
    let dir = install(&first, state.path()).unwrap();
    let before = std::fs::metadata(dir.join("plugin.dll")).unwrap();
    let another = zip_with(&[(
        "manifest.json",
        format!(r#"{{"version":"{ADDON_VERSION}"}}"#).as_bytes(),
    )]);
    assert_ne!(first, another);
    assert_eq!(install(&another, state.path()).unwrap(), dir);
    let after = std::fs::metadata(dir.join("plugin.dll")).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert_eq!(installed_from(state.path()), Some(Sha256Digest::of(&first)));
}

#[test]
fn every_change_to_the_folder_is_damage_and_an_install_repairs_it() {
    type Change = fn(&Path);
    let cases: [(&str, Change, &str, FileProblem); 9] = [
        (
            "changed, the same size",
            |dir| {
                let mut bytes = RUNTIME.to_vec();
                bytes[3] ^= 1;
                std::fs::write(dir.join("onnxruntime.dll"), bytes).unwrap();
            },
            "onnxruntime.dll",
            FileProblem::WrongDigest,
        ),
        (
            "a text file in place of the library",
            |dir| std::fs::write(dir.join("onnxruntime.dll"), "not a library").unwrap(),
            "onnxruntime.dll",
            FileProblem::WrongSize,
        ),
        (
            "cut",
            |dir| std::fs::write(dir.join("plugin.dll"), &PLUGIN[..10]).unwrap(),
            "plugin.dll",
            FileProblem::WrongSize,
        ),
        (
            "missing",
            |dir| std::fs::remove_file(dir.join("plugin.dll")).unwrap(),
            "plugin.dll",
            FileProblem::Missing,
        ),
        (
            "a changed licence text",
            |dir| std::fs::write(dir.join("LICENSE.txt"), "A licence text").unwrap(),
            "LICENSE.txt",
            FileProblem::WrongDigest,
        ),
        (
            "a foreign library",
            |dir| std::fs::write(dir.join("dxgi.DLL"), "x").unwrap(),
            "dxgi.DLL",
            FileProblem::Foreign,
        ),
        (
            "a folder, which can hold libraries the plugin looks for",
            |dir| std::fs::create_dir(dir.join("D3D12")).unwrap(),
            "D3D12",
            FileProblem::Foreign,
        ),
        (
            "a folder in place of a file",
            |dir| {
                std::fs::remove_file(dir.join("plugin.dll")).unwrap();
                std::fs::create_dir(dir.join("plugin.dll")).unwrap();
            },
            "plugin.dll",
            FileProblem::Foreign,
        ),
        (
            "an empty folder",
            |dir| {
                std::fs::remove_dir_all(dir).unwrap();
                std::fs::create_dir(dir).unwrap();
            },
            "onnxruntime.dll",
            FileProblem::Missing,
        ),
    ];
    for (what, change, file, problem) in cases {
        let state = tempfile::tempdir().unwrap();
        let dir = install(&good_zip(), state.path()).unwrap();
        change(&dir);
        assert_eq!(look(state.path()), damaged(file, problem), "{what}");

        assert_eq!(install(&good_zip(), state.path()).unwrap(), dir, "{what}");
        assert_eq!(look(state.path()), AddonState::Ready { dir }, "{what}");
        assert_eq!(
            everything(&addon_root(state.path())).len(),
            5,
            "{what}: something was left"
        );
    }
}

#[test]
fn an_examination_names_every_file() {
    let state = tempfile::tempdir().unwrap();
    let files = |state: &Path| {
        examine_with(&table(), state)
            .files
            .into_iter()
            .map(|file| (file.name, file.problem))
            .collect::<Vec<_>>()
    };
    assert!(files(state.path()).is_empty());
    let dir = install(&good_zip(), state.path()).unwrap();
    assert_eq!(
        files(state.path()),
        FILES.map(|(name, _)| (name.to_string(), None))
    );

    std::fs::write(dir.join("plugin.dll"), "changed").unwrap();
    std::fs::remove_file(dir.join("LICENSE.txt")).unwrap();
    std::fs::write(dir.join("dxgi.dll"), "x").unwrap();
    std::fs::write(dir.join("notes.txt"), "x").unwrap();
    let found = examine_with(&table(), state.path());
    assert_eq!(found.state, damaged("dxgi.dll", FileProblem::Foreign));
    assert_eq!(found.state, look(state.path()));
    assert_eq!(
        files(state.path()),
        [
            ("dxgi.dll", Some(FileProblem::Foreign)),
            ("onnxruntime.dll", None),
            ("plugin.dll", Some(FileProblem::WrongSize)),
            ("LICENSE.txt", Some(FileProblem::Missing)),
        ]
        .map(|(name, problem)| (name.to_string(), problem))
    );
    // The real table goes the same way.
    assert_eq!(examine(state.path()).files.len(), 2 + pinned_files().len());
}

#[test]
fn a_plain_note_in_the_folder_is_no_damage() {
    let state = tempfile::tempdir().unwrap();
    let dir = install(&good_zip(), state.path()).unwrap();
    std::fs::write(dir.join("desktop.ini"), "x").unwrap();
    assert_eq!(look(state.path()), AddonState::Ready { dir });
}

#[test]
fn a_file_in_place_of_a_folder_is_reported_and_replaced() {
    for depth in ["version", "root"] {
        let state = tempfile::tempdir().unwrap();
        let place = match depth {
            "version" => addon_dir(state.path()),
            _ => addon_root(state.path()),
        };
        std::fs::create_dir_all(place.parent().unwrap()).unwrap();
        std::fs::write(&place, "x").unwrap();
        let name = place.file_name().unwrap().to_str().unwrap();
        assert_eq!(look(state.path()), damaged(name, FileProblem::Foreign));
        let dir = install(&good_zip(), state.path()).unwrap();
        assert_eq!(look(state.path()), AddonState::Ready { dir });
    }
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempfile::tempdir().unwrap();
    let dir = install(&good_zip(), state.path()).unwrap();
    let file = dir.join("plugin.dll");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&file).is_ok() {
        return; // root reads everything
    }
    let AddonState::Damaged { file, problem } = look(state.path()) else {
        panic!("not damaged");
    };
    assert_eq!(file, "plugin.dll");
    assert!(matches!(problem, FileProblem::Unreadable(_)), "{problem}");

    // The folder itself.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let found = look(state.path());
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(&found, AddonState::Damaged { file, problem: FileProblem::Unreadable(_) }
            if file == ADDON_VERSION),
        "{found:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_root_that_cannot_be_listed_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempfile::tempdir().unwrap();
    let root = addon_root(state.path());
    std::fs::create_dir_all(root.join("ort1.0.0-webgpu0.1.0")).unwrap();
    // Its entries can be opened by name, but not listed.
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o100)).unwrap();
    let listed = std::fs::read_dir(&root).is_ok();
    let found = look(state.path());
    let others = remove_other_versions(state.path());
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    if listed {
        return; // root lists everything
    }
    assert!(
        matches!(&found, AddonState::Damaged { file, problem: FileProblem::Unreadable(_) }
            if file == "gpu"),
        "{found:?}"
    );
    let err = others.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(err.to_string().contains("gpu"), "{err}");
}

#[test]
fn a_lock_file_that_cannot_be_opened_is_named() {
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(addon_root(state.path())).unwrap();
    std::fs::create_dir(state.path().join("addons").join(".gpu.lock")).unwrap();
    let err = install(&good_zip(), state.path()).unwrap_err();
    assert!(err.to_string().contains(".gpu.lock"), "{err}");
    let err = remove(state.path()).unwrap_err();
    assert!(err.to_string().contains(".gpu.lock"), "{err}");
}

#[test]
fn a_refused_zip_says_what_to_do() {
    let other = manifest("ort9.9.9-webgpu9.9.9");
    let asset = addon_asset_name(env!("CARGO_PKG_VERSION"));
    for zip in [
        b"not a zip".to_vec(),
        zip_with(&[("manifest.json", &other)]),
        zip_with(&[("plugin.dll", b"bad")]),
    ] {
        let said = refused(&zip).to_string();
        assert!(said.contains(&asset), "{said}");
    }
}

#[test]
fn a_zip_with_a_name_outside_the_table_is_refused() {
    for name in [
        "../x.dll",
        "../../onnxruntime.dll",
        "/onnxruntime.dll",
        "C:\\onnxruntime.dll",
        "sub/onnxruntime.dll",
        "extra.dll",
        "ONNXRUNTIME.DLL",
        "installed-from",
        "README.txt",
    ] {
        let err = refused(&zip_with(&[(name, b"x")]));
        assert!(
            matches!(
                &err,
                AddonError::BadFile {
                    problem: FileProblem::Foreign,
                    ..
                }
            ),
            "{name}: {err}"
        );
    }
}

#[test]
fn a_zip_with_a_folder_or_a_link_is_refused() {
    let mut zip = zip::ZipWriter::new_append(Cursor::new(good_zip())).unwrap();
    zip.add_directory("sub", SimpleFileOptions::default())
        .unwrap();
    let err = refused(&zip.finish().unwrap().into_inner());
    assert!(
        matches!(&err, AddonError::BadFile { file, problem: FileProblem::Foreign } if file == "sub/"),
        "{err}"
    );

    // A link under a pinned name, and one in place of the manifest.
    for link in ["onnxruntime.dll", "manifest.json"] {
        let manifest = manifest(ADDON_VERSION);
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in [("manifest.json", manifest.as_slice())]
            .into_iter()
            .chain(FILES)
        {
            if name == link {
                zip.add_symlink(name, "/etc/passwd", SimpleFileOptions::default())
                    .unwrap();
            } else {
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                zip.write_all(bytes).unwrap();
            }
        }
        let err = refused(&zip.finish().unwrap().into_inner());
        assert!(
            matches!(&err, AddonError::BadFile { file, problem: FileProblem::Foreign } if file == link),
            "{err}"
        );
    }
}

/// `bytes` with every `from` replaced by `to`, which is as long.
fn patched(mut bytes: Vec<u8>, from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut at = 0;
    while at + from.len() <= bytes.len() {
        if bytes[at..].starts_with(from) {
            bytes[at..at + to.len()].copy_from_slice(to);
        }
        at += 1;
    }
    bytes
}

#[test]
fn a_zip_with_a_name_twice_is_refused() {
    // The zip writer refuses a second copy, so a name of the same length is
    // patched into one.
    for (name, bytes) in [("onnxruntime.dlX", RUNTIME), ("onnxruntime.dlX", b"evil")] {
        let zip = patched(
            zip_with(&[(name, bytes)]),
            name.as_bytes(),
            b"onnxruntime.dll",
        );
        let err = refused(&zip);
        assert!(matches!(err, AddonError::BadZip(_)), "{err}");
    }
}

#[test]
fn a_zip_with_a_missing_or_a_wrong_file_is_refused() {
    let manifest = manifest(ADDON_VERSION);
    let err = refused(&raw_zip(&[
        ("manifest.json", &manifest),
        FILES[0],
        FILES[2],
    ]));
    assert!(
        matches!(&err, AddonError::BadFile { file, problem: FileProblem::Missing } if file == "plugin.dll"),
        "{err}"
    );
    let err = refused(&raw_zip(&FILES));
    assert!(
        matches!(&err, AddonError::BadFile { file, problem: FileProblem::Missing } if file == "manifest.json"),
        "{err}"
    );

    let mut evil = PLUGIN.to_vec();
    evil[0] ^= 1;
    // A manifest that vouches for the changed file changes nothing.
    let vouching = format!(
        r#"{{"version": "{ADDON_VERSION}", "files": [{{"name": "plugin.dll", "sha256": "{}", "bytes": {}}}]}}"#,
        Sha256Digest::of(&evil).hex(),
        evil.len()
    );
    let err = refused(&zip_with(&[
        ("manifest.json", vouching.as_bytes()),
        ("plugin.dll", &evil),
    ]));
    assert!(
        matches!(&err, AddonError::BadFile { file, problem: FileProblem::WrongDigest } if file == "plugin.dll"),
        "{err}"
    );
    let err = refused(&zip_with(&[("plugin.dll", b"short")]));
    assert!(
        matches!(&err, AddonError::BadFile { file, problem: FileProblem::WrongSize } if file == "plugin.dll"),
        "{err}"
    );
}

#[test]
fn a_zip_bomb_is_refused_by_its_size_and_by_a_size_it_lies_about() {
    let bomb = vec![0_u8; 8 << 20];
    for name in ["plugin.dll", "manifest.json"] {
        let zip = zip_with(&[(name, &bomb)]);
        assert!(zip.len() < 100_000, "it is packed small");
        // The headers now claim the pinned size, or a small manifest.
        let lying = patched(
            zip.clone(),
            &(bomb.len() as u32).to_le_bytes(),
            &(PLUGIN.len() as u32).to_le_bytes(),
        );
        assert_ne!(zip, lying);
        let err = refused(&zip);
        assert!(
            matches!(&err, AddonError::BadFile { file, problem: FileProblem::WrongSize } if file == name),
            "{err}"
        );
        // Here the zip reader stops first, at the size the zip declares.
        let err = refused(&lying);
        assert!(
            matches!(&err, AddonError::BadZip(why) if why.starts_with(name)),
            "{err}"
        );
    }
}

#[test]
fn what_is_no_add_on_zip_is_refused() {
    refused(b"");
    refused(b"not a zip");
    let good = good_zip();
    refused(&good[..good.len() / 2]);
    refused(&good[..good.len() - 4]);
    refused(&zip_with(&[("manifest.json", b"not json")]));
    refused(&zip_with(&[("manifest.json", b"{}")]));
    refused(&zip_with(&[("manifest.json", b"\xff\xfe")]));
}

#[test]
fn a_refused_zip_leaves_a_damaged_folder_as_it_was() {
    let state = tempfile::tempdir().unwrap();
    let dir = install(&good_zip(), state.path()).unwrap();
    std::fs::write(dir.join("plugin.dll"), "changed").unwrap();
    let before = everything(state.path());
    install(&zip_with(&[("plugin.dll", b"bad")]), state.path()).unwrap_err();
    let mut evil = PLUGIN.to_vec();
    evil[0] ^= 1;
    install(&zip_with(&[("plugin.dll", &evil)]), state.path()).unwrap_err();
    assert_eq!(everything(state.path()), before);
    assert_eq!(std::fs::read(dir.join("plugin.dll")).unwrap(), b"changed");
}

/// What a run that died can leave beside the version folders.
fn plant_leftovers(state: &Path) {
    for name in [".staging-dead", ".old-dead"] {
        let left = addon_root(state).join(name);
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("onnxruntime.dll"), "half").unwrap();
    }
}

#[test]
fn leftovers_of_a_crash_are_no_add_on_and_the_next_run_removes_them() {
    let state = tempfile::tempdir().unwrap();
    plant_leftovers(state.path());
    assert_eq!(look(state.path()), AddonState::Absent);
    install(&good_zip(), state.path()).unwrap();
    assert_eq!(everything(&addon_root(state.path())).len(), 5);

    plant_leftovers(state.path());
    remove_other_versions(state.path()).unwrap();
    assert_eq!(everything(&addon_root(state.path())).len(), 5);
}

#[test]
fn installs_at_the_same_time_end_ready() {
    let state = tempfile::tempdir().unwrap();
    let zip = good_zip();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| install(&zip, state.path()).unwrap());
        }
    });
    assert!(matches!(look(state.path()), AddonState::Ready { .. }));
    assert_eq!(everything(&addon_root(state.path())).len(), 5);
}

#[test]
fn another_version_on_disk_is_named() {
    let state = tempfile::tempdir().unwrap();
    for name in [
        "ort1.1.0-webgpu0.1.0",
        "ort1.0.0-webgpu0.1.0",
        ".staging-x",
        "notes",
    ] {
        std::fs::create_dir_all(addon_root(state.path()).join(name)).unwrap();
    }
    std::fs::write(addon_root(state.path()).join("a-file"), "x").unwrap();
    assert_eq!(
        look(state.path()),
        AddonState::OtherVersion {
            found: vec![
                "ort1.0.0-webgpu0.1.0".to_string(),
                "ort1.1.0-webgpu0.1.0".to_string()
            ]
        }
    );
}

#[test]
fn remove_takes_everything_of_the_add_on_and_nothing_else() {
    let state = tempfile::tempdir().unwrap();
    assert!(!remove(state.path()).unwrap());
    assert!(everything(state.path()).is_empty(), "nothing was created");

    install(&good_zip(), state.path()).unwrap();
    std::fs::create_dir(addon_root(state.path()).join("ort1.0.0-webgpu0.1.0")).unwrap();
    plant_leftovers(state.path());
    let neighbour = state.path().join("addons").join("other");
    std::fs::create_dir(&neighbour).unwrap();
    std::fs::write(state.path().join("index.db"), "x").unwrap();

    assert!(remove(state.path()).unwrap());
    assert!(!addon_root(state.path()).exists());
    assert_eq!(look(state.path()), AddonState::Absent);
    assert!(neighbour.is_dir() && state.path().join("index.db").is_file());
    assert!(!remove(state.path()).unwrap());

    install(&good_zip(), state.path()).unwrap();
    assert!(matches!(look(state.path()), AddonState::Ready { .. }));
}

/// Only what has our names is ours to delete.
#[test]
fn remove_leaves_a_folder_of_somebody_else() {
    let state = tempfile::tempdir().unwrap();
    let root = addon_root(state.path());
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::write(root.join("notes").join("keep"), "x").unwrap();
    std::fs::write(root.join("a-file"), "x").unwrap();
    assert!(!remove(state.path()).unwrap(), "there was no add-on");
    install(&good_zip(), state.path()).unwrap();
    assert!(remove(state.path()).unwrap());
    assert_eq!(look(state.path()), AddonState::Absent);
    assert!(root.join("notes").join("keep").is_file() && root.join("a-file").is_file());

    // What a run that died left behind is ours, and no add-on.
    plant_leftovers(state.path());
    assert!(!remove(state.path()).unwrap());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
}

/// The same files in a zip with other bytes, as another gzip makes them.
fn repacked_zip() -> Vec<u8> {
    let mut manifest = manifest(ADDON_VERSION);
    manifest.push(b'\n');
    zip_with(&[("manifest.json", &manifest)])
}

#[test]
fn the_same_files_in_another_zip_are_noted() {
    let state = tempfile::tempdir().unwrap();
    let note = |zip: &[u8]| note_same_files_with(&table(), zip, state.path());
    let (first, second) = (good_zip(), repacked_zip());
    assert_ne!(first, second);
    assert!(!note(&second));
    assert!(everything(state.path()).is_empty(), "nothing was created");

    let dir = install(&first, state.path()).unwrap();
    let before = everything(&dir);
    assert!(note(&second));
    assert_eq!(
        installed_from(state.path()),
        Some(Sha256Digest::of(&second))
    );
    assert_eq!(everything(&dir), before);
    assert_eq!(
        std::fs::read_dir(addon_root(state.path())).unwrap().count(),
        1
    );

    // Other files, or files that are not good any more, note nothing.
    assert!(!note(&zip_with(&[("plugin.dll", b"other bytes")])));
    std::fs::write(dir.join("plugin.dll"), "damaged").unwrap();
    assert!(!note(&first));
    assert_eq!(
        installed_from(state.path()),
        Some(Sha256Digest::of(&second))
    );
}

/// The answer is about the files. The note is only for the next time.
#[test]
fn a_note_that_cannot_be_written_changes_no_answer() {
    let state = tempfile::tempdir().unwrap();
    let dir = install(&good_zip(), state.path()).unwrap();
    std::fs::remove_file(dir.join("installed-from")).unwrap();
    // The lock cannot be taken.
    let lock = state.path().join("addons").join(".gpu.lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    assert!(note_same_files_with(
        &table(),
        &repacked_zip(),
        state.path()
    ));
    assert_eq!(installed_from(state.path()), None);
}

#[test]
fn remove_other_versions_keeps_the_current_folder() {
    let state = tempfile::tempdir().unwrap();
    remove_other_versions(state.path()).unwrap();
    assert!(everything(state.path()).is_empty(), "nothing was created");

    let dir = install(&good_zip(), state.path()).unwrap();
    let older = addon_root(state.path()).join("ort1.0.0-webgpu0.1.0");
    std::fs::create_dir(&older).unwrap();
    std::fs::write(older.join("onnxruntime.dll"), "old").unwrap();
    remove_other_versions(state.path()).unwrap();
    assert!(!older.exists());
    assert_eq!(look(state.path()), AddonState::Ready { dir });
}

/// A folder that somebody else made beside ours is no old add-on.
#[test]
fn a_folder_with_another_name_is_no_add_on_and_stays() {
    let state = tempfile::tempdir().unwrap();
    let notes = addon_root(state.path()).join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(notes.join("keep"), "x").unwrap();
    assert_eq!(look(state.path()), AddonState::Absent);
    assert!(remove_other_versions(state.path()).unwrap().is_empty());
    assert!(notes.join("keep").is_file());
}

/// Windows folders ignore case, so another case is still the current folder.
#[test]
fn remove_other_versions_keeps_the_current_folder_in_another_case() {
    let state = tempfile::tempdir().unwrap();
    let shouted = addon_root(state.path()).join(ADDON_VERSION.to_uppercase());
    std::fs::create_dir_all(&shouted).unwrap();
    remove_other_versions(state.path()).unwrap();
    assert!(shouted.is_dir());
}

#[cfg(unix)]
mod links {
    use std::os::unix::fs::symlink;

    use super::*;

    /// A folder outside the add-on, with a file that must survive.
    fn outside() -> tempfile::TempDir {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep"), "x").unwrap();
        outside
    }

    #[test]
    fn a_link_to_a_good_file_is_foreign() {
        let state = tempfile::tempdir().unwrap();
        let outside = outside();
        let dir = install(&good_zip(), state.path()).unwrap();
        let elsewhere = outside.path().join("plugin.dll");
        std::fs::rename(dir.join("plugin.dll"), &elsewhere).unwrap();
        symlink(&elsewhere, dir.join("plugin.dll")).unwrap();
        assert_eq!(
            look(state.path()),
            damaged("plugin.dll", FileProblem::Foreign)
        );
        install(&good_zip(), state.path()).unwrap();
        assert!(matches!(look(state.path()), AddonState::Ready { .. }));
        assert_eq!(std::fs::read(&elsewhere).unwrap(), PLUGIN);
    }

    #[test]
    fn a_linked_version_folder_is_foreign_and_only_the_link_goes() {
        let state = tempfile::tempdir().unwrap();
        let outside = outside();
        std::fs::create_dir_all(addon_root(state.path())).unwrap();
        symlink(outside.path(), addon_dir(state.path())).unwrap();
        assert_eq!(
            look(state.path()),
            damaged(ADDON_VERSION, FileProblem::Foreign)
        );
        install(&good_zip(), state.path()).unwrap();
        assert!(matches!(look(state.path()), AddonState::Ready { .. }));
        assert_eq!(everything(outside.path()), ["keep"]);
    }

    #[test]
    fn a_linked_root_is_foreign_and_only_the_link_goes() {
        let state = tempfile::tempdir().unwrap();
        let outside = outside();
        std::fs::create_dir(outside.path().join("ort1.0.0-webgpu0.1.0")).unwrap();
        std::fs::create_dir(state.path().join("addons")).unwrap();
        let link = || symlink(outside.path(), addon_root(state.path())).unwrap();

        link();
        assert_eq!(look(state.path()), damaged("gpu", FileProblem::Foreign));
        remove_other_versions(state.path()).unwrap();
        assert!(remove(state.path()).unwrap());
        assert!(!addon_root(state.path()).exists());

        link();
        install(&good_zip(), state.path()).unwrap();
        assert!(matches!(look(state.path()), AddonState::Ready { .. }));
        assert_eq!(everything(outside.path()), ["keep", "ort1.0.0-webgpu0.1.0"]);
    }

    #[test]
    fn removing_follows_no_link_inside_the_folder() {
        let state = tempfile::tempdir().unwrap();
        let outside = outside();
        let dir = install(&good_zip(), state.path()).unwrap();
        let root = addon_root(state.path());
        symlink(outside.path(), root.join("ort0.9.0-webgpu0.1.0")).unwrap();
        std::fs::create_dir(root.join("ort1.0.0-webgpu0.1.0")).unwrap();
        symlink(
            outside.path(),
            root.join("ort1.0.0-webgpu0.1.0").join("deep"),
        )
        .unwrap();
        remove_other_versions(state.path()).unwrap();
        assert_eq!(look(state.path()), AddonState::Ready { dir: dir.clone() });
        assert_eq!(everything(&root).len(), 5);

        symlink(outside.path(), dir.join("deep")).unwrap();
        symlink(outside.path(), root.join("ort0.9.0-webgpu0.1.0")).unwrap();
        assert!(remove(state.path()).unwrap());
        assert_eq!(everything(outside.path()), ["keep"]);
    }
}

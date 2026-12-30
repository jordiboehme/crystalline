//! The pin table of the GPU add-on (`crates/core/src/addon/pins.txt`): what
//! the add-on may hold, and that the build script takes it from there.

use std::collections::BTreeSet;
use std::path::Path;

use crystalline_core::addon::{ADDON_VERSION, addon_asset_name, pinned_files};

const PINS: &str = include_str!("../../src/addon/pins.txt");

/// The Visual C++ runtime files the add-on's DLLs import. They come from
/// Microsoft's own installer, never from the add-on.
const VISUAL_C_RUNTIME: [&str; 5] = [
    "msvcp140.dll",
    "msvcp140_1.dll",
    "msvcp140_atomic_wait.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
];

/// The name and the path in the package of every file line.
fn file_lines() -> Vec<(&'static str, &'static str)> {
    PINS.lines()
        .filter_map(
            |line| match line.split_whitespace().collect::<Vec<_>>()[..] {
                [_, _, name, path] if !line.starts_with('#') => Some((name, path)),
                _ => None,
            },
        )
        .collect()
}

#[test]
fn the_pin_table_parses_and_names_every_dll_once() {
    let names: Vec<&str> = pinned_files().iter().map(|file| file.name).collect();
    let distinct: BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        names.len(),
        "a name is there twice: {names:?}"
    );
    let dlls: BTreeSet<&str> = distinct
        .iter()
        .copied()
        .filter(|name| name.ends_with(".dll"))
        .collect();
    assert_eq!(
        dlls,
        BTreeSet::from([
            "dxcompiler.dll",
            "onnxruntime.dll",
            "onnxruntime_providers_webgpu.dll",
        ])
    );
    let texts: BTreeSet<&str> = distinct.difference(&dlls).copied().collect();
    assert_eq!(
        texts,
        BTreeSet::from([
            "LICENSE-DirectXShaderCompiler.txt",
            "LICENSE-onnxruntime.txt",
            "LICENSE-webgpu-plugin.txt",
            "ThirdPartyNotices-DirectXShaderCompiler.txt",
            "ThirdPartyNotices-onnxruntime.txt",
        ])
    );
    assert!(pinned_files().iter().all(|file| file.bytes > 0));
    // The helper of the tests below sees the same lines as the parser.
    let lines: Vec<&str> = file_lines().iter().map(|(name, _)| *name).collect();
    assert_eq!(lines, names);
    assert!(
        PINS.lines()
            .any(|line| line == format!("version {ADDON_VERSION}"))
    );
}

#[test]
fn no_pinned_file_lies_in_a_d3d12_folder() {
    for (name, path) in file_lines() {
        assert!(
            !path
                .to_ascii_lowercase()
                .split('/')
                .any(|part| part == "d3d12"),
            "{name} comes from the preview Agility SDK, which may not be shipped: {path}"
        );
    }
}

#[test]
fn the_pin_table_names_no_visual_c_runtime_file() {
    for (name, path) in file_lines() {
        let source = path.rsplit('/').next().unwrap_or(path);
        for file in [name, source] {
            assert!(
                !VISUAL_C_RUNTIME.contains(&file.to_ascii_lowercase().as_str()),
                "{file} is a Visual C++ runtime file"
            );
        }
    }
}

#[test]
fn the_asset_name_carries_the_version_and_the_platform() {
    assert_eq!(
        addon_asset_name("0.43.0"),
        "crystalline-gpu-v0.43.0-windows-amd64.zip"
    );
}

/// The script takes every version, address and hash from the pin table, so
/// the zip and the binary cannot disagree.
#[test]
fn the_script_holds_no_digest_of_its_own() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/gpu-addon.sh");
    let script = std::fs::read_to_string(script).expect("scripts/gpu-addon.sh is readable");
    assert!(script.contains("crates/core/src/addon/pins.txt"));
    let longest = script
        .split(|c: char| !c.is_ascii_hexdigit())
        .map(str::len)
        .max();
    assert!(longest < Some(40), "the script holds a digest: {longest:?}");
    assert!(!script.contains("://"), "the script holds an address");
    assert!(!script.contains(ADDON_VERSION));
}

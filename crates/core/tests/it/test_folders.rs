//! Every crate that depends on crystalline-core builds its tests with the
//! `testing` feature, which puts the guard over the config and state folders
//! in (`config::test_guard`). A crate without it runs its tests against the
//! folders of the person who runs them.
//!
//! The feature reaches a crate's tests through its own dev-dependencies,
//! directly or along the `[features]` tables of the workspace's manifests
//! (engine's `testing` feature, for one). Features of normal dependencies
//! are not followed: a release build must not have it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use toml::{Table, Value};

/// The workspace's manifests by package name.
fn manifests() -> BTreeMap<String, Table> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(crates).expect("crates folder") {
        let file = entry.expect("crate entry").path().join("Cargo.toml");
        if !file.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&file).expect("readable manifest");
        let manifest: Table = toml::from_str(&text).expect("a manifest that reads");
        let name = manifest["package"]["name"].as_str().expect("a name");
        out.insert(name.to_string(), manifest);
    }
    out
}

/// Whether any dependency table of `manifest` names `package`.
fn depends_on(manifest: &Table, package: &str) -> bool {
    let tables = ["dependencies", "dev-dependencies"];
    let targets = manifest
        .get("target")
        .and_then(Value::as_table)
        .into_iter()
        .flat_map(|targets| targets.values().filter_map(Value::as_table));
    std::iter::once(manifest).chain(targets).any(|at| {
        tables
            .iter()
            .any(|t| at.get(*t).and_then(|d| d.get(package)).is_some())
    })
}

/// Whether the dev-dependencies of `manifest` turn on `testing` of
/// crystalline-core.
fn tests_have_the_guard(manifest: &Table, all: &BTreeMap<String, Table>) -> bool {
    let mut open: Vec<(String, String)> = Vec::new();
    let dev = manifest.get("dev-dependencies").and_then(Value::as_table);
    for (package, spec) in dev.into_iter().flatten() {
        let features = spec.get("features").and_then(Value::as_array);
        for feature in features.into_iter().flatten().filter_map(Value::as_str) {
            open.push((package.clone(), feature.to_string()));
        }
    }
    let mut seen = BTreeSet::new();
    while let Some((package, feature)) = open.pop() {
        if package == "crystalline-core" && feature == "testing" {
            return true;
        }
        if !seen.insert((package.clone(), feature.clone())) {
            continue;
        }
        let enables = all
            .get(&package)
            .and_then(|m| m.get("features"))
            .and_then(|f| f.get(&feature))
            .and_then(Value::as_array);
        for one in enables.into_iter().flatten().filter_map(Value::as_str) {
            match one.split_once('/') {
                Some((other, f)) => {
                    open.push((other.trim_end_matches('?').to_string(), f.to_string()))
                }
                None => open.push((package.clone(), one.to_string())),
            }
        }
    }
    false
}

#[test]
fn every_crate_on_core_tests_with_the_folder_guard() {
    let all = manifests();
    assert!(all.len() > 5, "the workspace's manifests were not found");
    let without: Vec<&String> = all
        .iter()
        .filter(|(name, m)| {
            name.as_str() == "crystalline-core" || depends_on(m, "crystalline-core")
        })
        .filter(|(_, m)| !tests_have_the_guard(m, &all))
        .map(|(name, _)| name)
        .collect();
    assert!(
        without.is_empty(),
        "these crates build their tests without crystalline-core's `testing` feature, \
         so their tests use the config and state folders of whoever runs them: \
         {without:?}. Add it to their dev-dependencies. The guard also takes a test \
         binary to be one in a `deps` folder, so a cargo change of that layout breaks it."
    );
}

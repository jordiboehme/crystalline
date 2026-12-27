//! The install marker each package ships beside the binary, and the
//! official-build flag, read from the packaging sources: the packages are
//! only built by the release workflow, and this keeps their sources in
//! step with what `crystalline_core::update::detect` reads on every
//! platform.
//!
//! Detection resolves each marker from the canonical exe's folder: the
//! .deb and Docker marker at `../lib/crystalline/install-source`, the
//! Homebrew one at `../libexec/install-source` and the MSI one beside the
//! exe (pinned in `wix.rs`).

use std::path::PathBuf;

use crystalline_core::update::MARKER_FILE;

/// A file of the repository, by its path from the root.
fn repo_file(path: &str) -> String {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("cannot read {}: {e}", full.display()))
}

/// A marker file's bytes, `None` when it is missing.
fn marker(path: &str) -> Option<String> {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    std::fs::read_to_string(full).ok()
}

/// The .deb installs `usr/lib/crystalline/install-source`, saying `deb`,
/// next to the `usr/lib` its `usr/bin/crystalline` reads as
/// `../lib/crystalline`.
#[test]
fn the_deb_ships_the_marker() {
    let manifest: toml::Table = repo_file("crates/cli/Cargo.toml")
        .parse()
        .expect("crates/cli/Cargo.toml parses");
    let assets = manifest["package"]["metadata"]["deb"]["assets"]
        .as_array()
        .expect("[package.metadata.deb] has assets");
    let rows: Vec<Vec<&str>> = assets
        .iter()
        .map(|row| {
            row.as_array()
                .expect("an asset row is an array")
                .iter()
                .map(|cell| cell.as_str().expect("an asset cell is a string"))
                .collect()
        })
        .collect();
    assert!(
        rows.contains(&vec!["target/release/crystalline", "usr/bin/", "755"]),
        "the binary goes to usr/bin, which the marker path below assumes"
    );
    let source = format!("debian/{MARKER_FILE}");
    let target = format!("usr/lib/crystalline/{MARKER_FILE}");
    assert!(
        rows.contains(&vec![source.as_str(), target.as_str(), "644"]),
        "no [{source}, {target}, 644] row in {rows:?}"
    );
    assert_eq!(
        marker(&format!("crates/cli/{source}")).as_deref(),
        Some("deb\n")
    );
}

/// The Homebrew formula release.yml writes installs the binary with
/// `bin.install` and writes `libexec/install-source`, saying `homebrew`,
/// in the same `install`.
#[test]
fn the_formula_writes_the_marker() {
    let workflow: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&repo_file(".github/workflows/release.yml"))
            .expect("release.yml parses");
    let steps = workflow["jobs"]["homebrew"]["steps"]
        .as_sequence()
        .expect("the homebrew job has steps");
    let script = steps
        .iter()
        .filter_map(|step| step["run"].as_str())
        .find(|run| run.contains("<< FORMULA"))
        .expect("a homebrew step writes the formula");
    let body = script
        .split_once("<< FORMULA\n")
        .and_then(|(_, rest)| rest.split_once("\nFORMULA"))
        .map(|(body, _)| body)
        .expect("the formula heredoc closes");
    let install = body
        .split_once("def install\n")
        .and_then(|(_, rest)| rest.split_once("\n  end\n"))
        .map(|(install, _)| install)
        .expect("the formula has an install method");
    let lines: Vec<&str> = install.lines().map(str::trim).collect();
    assert_eq!(
        lines,
        [
            r#"bin.install "crystalline""#,
            &format!(r#"(libexec/"{MARKER_FILE}").write "homebrew\n""#),
        ],
        "the formula's install"
    );
}

/// The lines of one Dockerfile stage that start with `COPY `.
fn copies(stage: &str) -> Vec<&str> {
    stage
        .lines()
        .filter(|line| line.starts_with("COPY "))
        .collect()
}

/// The image copies `docker/install-source`, saying `docker`, to
/// `/usr/local/lib/crystalline/`, beside the `/usr/local/bin` the binary
/// goes to: in the `runtime` stage (so the model variant inherits it),
/// owned by root (no `--chown`) and read-only, with no `RUN` step. The
/// Kubernetes runner image, which copies that binary into a Node image,
/// ships its own copy of the marker in the same place.
#[test]
fn the_dockerfile_ships_the_marker() {
    let target = format!("/usr/local/lib/crystalline/{MARKER_FILE}");
    let dockerfile = repo_file("Dockerfile");
    let runtime = dockerfile
        .split_once(" AS runtime\n")
        .and_then(|(_, rest)| rest.split("\nFROM ").next())
        .expect("the Dockerfile has a runtime stage");
    let runner = repo_file("examples/kubernetes/Dockerfile");
    let images = [
        (
            "Dockerfile",
            copies(runtime),
            format!("docker/{MARKER_FILE}"),
        ),
        (
            "examples/kubernetes/Dockerfile",
            copies(&runner),
            format!("examples/kubernetes/{MARKER_FILE}"),
        ),
    ];
    for (file, copies, source) in images {
        assert!(
            copies
                .iter()
                .any(|line| line.ends_with(" /usr/local/bin/crystalline")),
            "{file}: the binary goes to /usr/local/bin, which the marker path assumes"
        );
        // The source is relative to the build context: the repository root
        // for the image, the example's folder for the runner.
        let relative = if file == "Dockerfile" {
            source.as_str()
        } else {
            MARKER_FILE
        };
        let line = format!("COPY --chmod=0444 {relative} {target}");
        assert!(
            copies.contains(&line.as_str()),
            "{file}: no `{line}` in {copies:?}"
        );
        assert_eq!(marker(&source).as_deref(), Some("docker\n"), "{source}");
    }
    assert!(
        !dockerfile.lines().any(|line| line.starts_with("RUN ")),
        "the image has no RUN step"
    );
    let ignored = repo_file(".dockerignore");
    assert!(
        !ignored
            .lines()
            .any(|line| line.trim_start_matches('/').starts_with("docker")),
        ".dockerignore keeps docker/ in the build context"
    );
}

/// `CRYSTALLINE_OFFICIAL_BUILD` is `1` only when build.yml is called with
/// a release tag (a dry run passes none), set in the build job and nowhere
/// else in any workflow.
#[test]
fn official_flag_only_for_tagged_builds() {
    const NAME: &str = "CRYSTALLINE_OFFICIAL_BUILD";
    let text = repo_file(".github/workflows/build.yml");
    let workflow: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text).expect("build.yml parses");
    assert_eq!(
        workflow["jobs"]["build"]["env"][NAME].as_str(),
        Some("${{ inputs.tag != '' && '1' || '' }}"),
        "the build job sets the flag from the tag input"
    );
    assert_eq!(text.matches(NAME).count(), 1, "build.yml names it once");
    let workflows = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    for entry in std::fs::read_dir(&workflows).expect("the workflows folder") {
        let path = entry.expect("a workflow entry").path();
        if path.file_name().is_some_and(|name| name == "build.yml") {
            continue;
        }
        let other = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            !other.contains(NAME),
            "{} must not set {NAME}",
            path.display()
        );
    }
}

/// release.yml makes `SHA256SUMS` twice, in the `checksums` job for the
/// signature and in `publish` from the files it ships, and publish compares
/// the two byte for byte. The two collect steps must stay the same text, or
/// every release fails at that compare.
#[test]
fn the_two_checksum_steps_are_the_same() {
    let workflow: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&repo_file(".github/workflows/release.yml"))
            .expect("release.yml parses");
    let collect = |job: &str| -> String {
        workflow["jobs"][job]["steps"]
            .as_sequence()
            .unwrap_or_else(|| panic!("the {job} job has steps"))
            .iter()
            .find(|step| step["name"].as_str() == Some("Collect archives and generate checksums"))
            .and_then(|step| step["run"].as_str())
            .unwrap_or_else(|| panic!("the {job} job collects the archives"))
            .to_string()
    };
    let checksums = collect("checksums");
    assert!(
        checksums.contains("LC_ALL=C sha256sum"),
        "the glob order is fixed"
    );
    assert_eq!(checksums, collect("publish"));
}

/// CI calls release.yml as a reusable workflow. A secret release.yml declares
/// but the call does not name resolves to an empty string there, even in a
/// job with the `release` environment that holds it, so the call must name
/// every declared secret. The 0.34.0 release first failed at signing that
/// way: `MINISIGN_SECRET_KEY` was declared and not named.
#[test]
fn ci_names_every_secret_the_release_declares() {
    let release: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&repo_file(".github/workflows/release.yml"))
            .expect("release.yml parses");
    let ci: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&repo_file(".github/workflows/ci.yml")).expect("ci.yml parses");
    let declared: Vec<String> = release["on"]["workflow_call"]["secrets"]
        .as_mapping()
        .expect("release.yml declares its secrets")
        .keys()
        .filter_map(|key| key.as_str().map(str::to_string))
        .collect();
    assert!(declared.iter().any(|name| name == "MINISIGN_SECRET_KEY"));
    assert!(declared.iter().any(|name| name == "MINISIGN_PQ_SECRET_KEY"));
    let passed = ci["jobs"]["release"]["secrets"]
        .as_mapping()
        .expect("ci.yml's release job names its secrets");
    for name in &declared {
        assert_eq!(
            passed
                .get(serde_yaml_ng::Value::String(name.clone()))
                .and_then(|value| value.as_str()),
            Some(format!("${{{{ secrets.{name} }}}}").as_str()),
            "ci.yml's release call must name {name}"
        );
    }
}

/// Every release carries both signatures, so every check release.yml runs
/// on them names the post-quantum one: `update verify-sums` without
/// `--minisig2` would pass a release whose `SHA256SUMS.minisig2` is missing
/// or never checked. The sign job makes both with their pinned tools and
/// shreds both keys.
#[test]
fn the_release_signs_and_checks_both_signatures() {
    let text = repo_file(".github/workflows/release.yml");
    let checks: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("update verify-sums"))
        .collect();
    assert_eq!(checks.len(), 2, "check-signature and publish: {checks:?}");
    for line in checks {
        assert!(
            line.contains("SHA256SUMS.minisig --minisig2 ")
                && line.trim_end().ends_with("/SHA256SUMS.minisig2"),
            "{line}"
        );
    }
    let workflow: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&text).expect("release.yml parses");
    let sign: Vec<String> = workflow["jobs"]["sign"]["steps"]
        .as_sequence()
        .expect("the sign job has steps")
        .iter()
        .filter_map(|step| step["run"].as_str().map(str::to_string))
        .collect();
    let sign = sign.join("\n");
    for needle in [
        "minisign -S -s \"$key\" -t \"tag:${TAG}\" -m SHA256SUMS -x SHA256SUMS.minisig < /dev/null",
        "minisign2 -S -s \"$pq_key\" -t \"tag:${TAG}\" -m SHA256SUMS -x SHA256SUMS.minisig2 < /dev/null",
        "\"$RUNNER_TEMP/minisign.key\" \"$RUNNER_TEMP/minisign2.key\"",
        "shred -u",
    ] {
        assert!(sign.contains(needle), "the sign job runs {needle}");
    }
    assert!(
        text.contains("            SHA256SUMS.minisig2 \\\n"),
        "publish checks the second signature as an attestation subject"
    );
}

/// Every `CRYSTALLINE_TEST_UPDATE_*` name any crate under crates/ holds is
/// in the seam loop of release.yml's `check-signature` job, which fails a release
/// whose binary carries one. A seam added to the code and not to the loop
/// would ship unseen. The seam that records a metric for a test is in the loop
/// too.
#[test]
fn the_release_checks_every_updater_seam() {
    let workflow: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&repo_file(".github/workflows/release.yml"))
            .expect("release.yml parses");
    let check = workflow["jobs"]["check-signature"]["steps"]
        .as_sequence()
        .expect("the check-signature job has steps")
        .iter()
        .filter_map(|step| step["run"].as_str())
        .find(|run| run.contains("for seam in "))
        .expect("a step loops over the seams");
    let looped: Vec<&str> = check
        .lines()
        .find_map(|line| line.trim().strip_prefix("for seam in "))
        .and_then(|rest| rest.strip_suffix("; do"))
        .expect("the loop line")
        .split_whitespace()
        .collect();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut found = std::collections::BTreeSet::new();
    // Every crate under crates/, its sources, tests and build scripts alike.
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("the crates folder")
        .map(|entry| entry.expect("a crate").path())
        .filter(|path| path.is_dir())
        .collect();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("a source folder") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("a source file");
            for (at, _) in text.match_indices("CRYSTALLINE_TEST_UPDATE_") {
                let name: String = text[at..]
                    .chars()
                    .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                    .collect();
                if name != "CRYSTALLINE_TEST_UPDATE_" {
                    found.insert(name);
                }
            }
            // A name built another way (`concat!`, `format!` or a prefix
            // constant) would never show whole: every `TEST_UPDATE_` in the
            // shipped sources must be part of a whole name the loop above
            // saw. Tests (this one among them) may name the prefix alone.
            let shipped = path.components().any(|part| part.as_os_str() == "src");
            for (at, _) in text.match_indices("TEST_UPDATE_").filter(|_| shipped) {
                let whole = text[..at].ends_with("CRYSTALLINE_")
                    && text[at + "TEST_UPDATE_".len()..]
                        .starts_with(|c: char| c.is_ascii_uppercase());
                assert!(
                    whole,
                    "{}: a seam name built in pieces near byte {at}; spell it whole so the release check sees it",
                    path.display()
                );
            }
        }
    }
    assert!(found.len() >= 4, "the four updater seams: {found:?}");
    for name in &found {
        assert!(
            looped.contains(&name.as_str()),
            "release.yml's seam loop misses {name}"
        );
    }
    assert!(looped.contains(&"CRYSTALLINE_TEST_METRICS_SAMPLE"));
}

/// The macOS signing step in build.yml reads the Team ID from the
/// `APPLE_TEAM_ID` line of `crates/core/src/update/mod.rs` with `sed`.
/// A reformatted constant would make that read come out empty and fail
/// the release at its first signing leg, so the line keeps the shape the
/// `sed` matches and holds the constant's value.
#[test]
fn build_yml_reads_the_compiled_in_team_id() {
    let build = repo_file(".github/workflows/build.yml");
    assert!(
        build.contains(
            r#"sed -n 's/^pub const APPLE_TEAM_ID: &str = "\([A-Z0-9]*\)";$/\1/p' "$GITHUB_WORKSPACE/crates/core/src/update/mod.rs""#
        ),
        "build.yml reads the Team ID from the source"
    );
    assert!(
        !build.contains("TeamIdentifier=${APPLE_TEAM_ID}"),
        "the Team ID is not taken from the secret"
    );
    let source = repo_file("crates/core/src/update/mod.rs");
    // The lines the `sed` prints a value for: the whole line in this shape.
    let matched: Vec<&str> = source
        .lines()
        .filter_map(|l| {
            l.strip_prefix("pub const APPLE_TEAM_ID: &str = \"")?
                .strip_suffix("\";")
                .filter(|id| {
                    id.chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                })
        })
        .collect();
    assert_eq!(
        matched,
        [crystalline_core::update::APPLE_TEAM_ID],
        "exactly one line the sed reads, holding the constant's value"
    );
    assert!(
        crystalline_core::update::APPLE_TEAM_ID
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    );
}

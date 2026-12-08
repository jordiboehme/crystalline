//! The served bytes of a skill engram, pinned: the generated `SKILL.md` and
//! the digest of every file the skill serves. A change to the key order, the
//! quoting, the link rewriting or the line endings moves this snapshot, so the
//! same engram serves the same bytes in every release.

use std::path::{Path, PathBuf};

use crystalline_core::provision::sha256_hex;
use crystalline_core::skill_engram::{LinkAddresses, SkillEngram};

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/skill-engram")
}

/// Every file below `dir`, as paths relative to `dir` with `/` separators.
fn files_below(dir: &Path, rel: &str, out: &mut Vec<(String, Vec<u8>)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let child = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if path.is_dir() {
            files_below(&path, &child, out);
        } else {
            out.push((child, std::fs::read(&path).unwrap()));
        }
    }
}

#[test]
fn the_generated_skill_md_and_digests_are_pinned() {
    let root = fixture_root();
    let rel = "agent-skills/release-checks.md";
    let source = std::fs::read_to_string(root.join(rel)).unwrap();
    let skill = SkillEngram::from_source(rel, &source).expect("a skill engram");
    assert!(skill.findings().is_empty(), "{:?}", skill.findings());
    let addresses = LinkAddresses::from([
        (
            "Release Notes".to_string(),
            "crystalline://eng/release-notes".to_string(),
        ),
        (
            "Release Process".to_string(),
            "crystalline://eng/guides/release-process".to_string(),
        ),
    ]);
    let md = skill.skill_md("eng", &addresses);

    let mut files = vec![("SKILL.md".to_string(), md.clone().into_bytes())];
    files_below(&root.join("assets/skills/release-checks"), "", &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let lines: Vec<String> = files
        .iter()
        .map(|(path, bytes)| format!("{path} sha256:{} {}", sha256_hex(bytes), bytes.len()))
        .collect();
    insta::assert_snapshot!(
        "skill_engram_release_checks",
        format!("{md}\n---- digests ----\n{}", lines.join("\n"))
    );
}

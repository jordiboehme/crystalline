//! A fast, synthetic smoke test for the verify engine, ahead of the larger
//! fixture-corpus integration tests owned by the CLI crate. Exercises the
//! scanner, a representative rule from each family and the JSON/github
//! reporters against a couple of temp-dir domains.

use std::fs;
use std::path::Path;

use crystalline_core::parse_engram;
use crystalline_core::verify::{self, Format, Severity, VerifyOptions};
use tempfile::tempdir;

fn write(dir: &std::path::Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[test]
fn good_domain_has_no_issues() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Facts about the solar system\n\n## When to Use\n\n- When asked about moons or planets\n",
    );
    write(
        dir.path(),
        "phobos.md",
        "---\ntype: engram\ntitle: Phobos\npermalink: phobos\ntags:\n- moons\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Phobos\n\nThe larger and closer of the two small moons that orbit Mars. It completes\nan orbit in under eight hours.\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert_eq!(
        report.issues.iter().map(|i| i.rule).collect::<Vec<_>>(),
        Vec::<&str>::new(),
        "unexpected issues: {:#?}",
        report.issues
    );
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.summary.domains, 1);
    assert_eq!(report.summary.files_scanned, 2);
}

#[test]
fn reserved_index_and_log_files_are_skipped_entirely() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Facts about the solar system\n\n## When to Use\n\n- When asked about moons or planets\n",
    );
    // A spec-correct index file carries no frontmatter at all, and a log file
    // is free prose: verifying either would flag a perfectly valid file, so
    // both are skipped before any rule sees them.
    write(
        dir.path(),
        "index.md",
        "# Contents\n\n* [MANIFEST](MANIFEST.md)\n* [moons/](moons/)\n",
    );
    write(dir.path(), "moons/log.md", "# Log\n\n- Added Phobos\n");
    write(
        dir.path(),
        "moons/phobos.md",
        "---\ntype: engram\ntitle: Phobos\npermalink: moons/phobos\ntags:\n- moons\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Phobos\n\nThe larger and closer of the two small moons that orbit Mars. It completes\nan orbit in under eight hours.\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert_eq!(
        report.issues.iter().map(|i| i.rule).collect::<Vec<_>>(),
        Vec::<&str>::new(),
        "unexpected issues: {:#?}",
        report.issues
    );
    assert_eq!(
        report.summary.files_scanned, 2,
        "only the two concept documents are scanned"
    );
}

#[test]
fn missing_manifest_is_m001_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "phobos.md",
        "---\ntype: engram\ntitle: Phobos\npermalink: phobos\ntags:\n- moons\nstatus: current\nrecorded_at: 2026-01-01\n---\n\nBody text with enough lines.\nSecond line.\nThird line.\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.rule == "M001" && i.severity == Severity::Error)
    );
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn required_field_and_encoding_and_temporal_and_quality_rules_fire() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Gardening facts\n\n## When to Use\n\n- When asked about plants\n",
    );
    // Missing tags/status/recorded_at, near-empty body -> E004, T001 (x2), Q001.
    write(
        dir.path(),
        "bad.md",
        "---\ntype: engram\ntitle: Bad Engram\npermalink: bad\n---\n\nOne line only.\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let rules: Vec<&str> = report.issues.iter().map(|i| i.rule).collect();
    assert!(rules.contains(&"E004"), "{rules:?}");
    assert!(rules.contains(&"T001"), "{rules:?}");
    assert!(rules.contains(&"Q001"), "{rules:?}");
}

#[test]
fn a_timestamp_in_a_date_field_is_a_t003_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Facts about time\n\n## When to Use\n\n- When asked about dates\n",
    );
    // A day-granular field carrying an RFC 3339 timestamp: the parser parks it
    // in `extra`, so the temporal rule flags it as not a plain ISO date.
    write(
        dir.path(),
        "timey.md",
        "---\ntype: engram\ntitle: Timey\npermalink: timey\ntags:\n- t\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\nvalid_from: 2026-07-15T10:30:00Z\n---\n\n# Timey\n\nA date field must be a plain ISO date, never a full timestamp with a time.\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let t003 = report
        .issues
        .iter()
        .find(|i| i.rule == "T003" && i.path.ends_with("timey.md"))
        .expect("T003 present");
    assert_eq!(t003.severity, Severity::Error);
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn check_temporal_reports_a_malformed_verified_entry() {
    // An entry without a `by` actor cannot be read as an OKF verification, so
    // it is flagged the same way a malformed `generated` block is.
    let engram = parse_engram(
        "---\ntype: engram\ntitle: Trusty\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\nverified:\n- at: 2026-07-27T09:15:00+00:00\n---\n\nBody.\n",
    )
    .unwrap();
    let issues = verify::check_temporal(Path::new("trusty.md"), &engram);
    let issue = issues
        .iter()
        .find(|i| i.rule == "T003")
        .expect("T003 present");
    assert_eq!(issue.severity, Severity::Error);
    assert!(issue.message.contains("verified"), "{}", issue.message);
}

#[test]
fn check_temporal_reports_timestamp_and_sentinel_together() {
    // `valid_from` carries a timestamp (T003) and `valid_to` a sentinel
    // far-future date (T008); the per-engram check surfaces both.
    let engram = parse_engram(
        "---\ntype: engram\ntitle: Timey\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\nvalid_from: 2026-07-15T10:30:00Z\nvalid_to: 9000-01-01\n---\n\nBody.\n",
    )
    .unwrap();
    let issues = verify::check_temporal(Path::new("timey.md"), &engram);
    let rules: Vec<&str> = issues.iter().map(|i| i.rule).collect();
    assert!(rules.contains(&"T003"), "{rules:?}");
    assert!(rules.contains(&"T008"), "{rules:?}");
}

#[test]
fn domain_prefixed_permalink_is_e008_warning() {
    let dir = tempdir().unwrap();
    // The domain root's folder name IS the domain name the scanner derives.
    let root = dir.path().join("astronomy");
    write(
        &root,
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Facts about the solar system\n\n## When to Use\n\n- When asked about moons or planets\n",
    );
    // The permalink repeats the domain name without a folder to justify it.
    write(
        &root,
        "phobos.md",
        "---\ntype: engram\ntitle: Phobos\npermalink: astronomy/phobos\ntags:\n- moons\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Phobos\n\nThe larger and closer of the two small moons that orbit Mars. It completes\nan orbit in under eight hours.\n",
    );

    let report = verify::verify_paths([&root], &VerifyOptions::default()).unwrap();
    let e008 = report
        .issues
        .iter()
        .find(|i| i.rule == "E008")
        .expect("E008 present");
    assert_eq!(e008.severity, Severity::Warning);
    assert!(e008.message.contains("domain-relative"), "{}", e008.message);
    // A warning alone never fails the run.
    assert_eq!(report.exit_code(), 0);
}

#[test]
fn a_real_subfolder_sharing_the_domain_name_is_not_e008() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("astronomy");
    write(
        &root,
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Facts about the solar system\n\n## When to Use\n\n- When asked about moons or planets\n",
    );
    // The file genuinely lives in a subfolder named like the domain, so the
    // permalink is the path made explicit - correct by path, not a prefix.
    write(
        &root,
        "astronomy/deimos.md",
        "---\ntype: engram\ntitle: Deimos\npermalink: astronomy/deimos\ntags:\n- moons\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Deimos\n\nThe smaller and farther of the two moons of Mars. It completes an orbit\nin about thirty hours.\n",
    );

    let report = verify::verify_paths([&root], &VerifyOptions::default()).unwrap();
    assert!(
        !report.issues.iter().any(|i| i.rule == "E008"),
        "a path-explained prefix must not warn: {:#?}",
        report.issues
    );
}

#[test]
fn strict_promotes_warning_rules_to_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Gardening facts\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m101 = report
        .issues
        .iter()
        .find(|i| i.rule == "M101")
        .expect("M101 present");
    assert_eq!(m101.severity, Severity::Warning);

    let strict = VerifyOptions {
        strict: true,
        ..Default::default()
    };
    let report = verify::verify_paths([dir.path()], &strict).unwrap();
    let m101 = report
        .issues
        .iter()
        .find(|i| i.rule == "M101")
        .expect("M101 present");
    assert_eq!(m101.severity, Severity::Error);
    assert_eq!(report.exit_code(), 1);
}

// --- The domain's own verify settings (M108, issue 101) ------------------------

const CLEAN_MANIFEST: &str = "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Gardening facts\n\n## When to Use\n\n- When asked about gardens\n";

#[test]
fn an_unknown_severity_word_is_one_m108_warning_naming_rule_and_word() {
    let dir = tempdir().unwrap();
    write(dir.path(), "MANIFEST.md", CLEAN_MANIFEST);
    write(
        dir.path(),
        ".crystalline.yaml",
        "verify:\n  rules:\n    E007: of\n    L003: warnig\n    M101: off\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m108: Vec<_> = report.issues.iter().filter(|i| i.rule == "M108").collect();
    assert_eq!(m108.len(), 2, "{:#?}", report.issues);
    assert!(m108.iter().all(|i| i.severity == Severity::Warning));
    assert!(
        m108.iter()
            .all(|i| i.path.to_string_lossy().ends_with(".crystalline.yaml")),
        "{m108:#?}"
    );
    assert!(m108[0].message.contains("E007") && m108[0].message.contains("'of'"));
    assert!(m108[1].message.contains("L003") && m108[1].message.contains("'warnig'"));
    assert_eq!(
        report.exit_code(),
        0,
        "a config typo never fails verify on its own"
    );
}

#[test]
fn a_config_file_that_does_not_parse_is_one_m108_warning() {
    let dir = tempdir().unwrap();
    write(dir.path(), "MANIFEST.md", CLEAN_MANIFEST);
    write(
        dir.path(),
        ".crystalline.yaml",
        "verify:\n  rules: [unclosed\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m108: Vec<_> = report.issues.iter().filter(|i| i.rule == "M108").collect();
    assert_eq!(m108.len(), 1, "{:#?}", report.issues);
    assert!(
        m108[0].message.contains("does not parse"),
        "{}",
        m108[0].message
    );
    // The fix hint is about the YAML that failed to parse, not the
    // severity-word hint every unknown-word M108 carries: a parse failure
    // pointed at "off, error, warning or info" is a fix for a problem the
    // file does not have.
    let fix = m108[0].fix.as_deref().unwrap_or("");
    assert!(fix.contains("YAML"), "{fix}");
    assert!(
        !fix.to_lowercase().contains("off")
            && !fix.to_lowercase().contains("error")
            && !fix.to_lowercase().contains("warning")
            && !fix.to_lowercase().contains("info"),
        "the parse-failure hint must not mention severity words: {fix}"
    );
}

#[test]
fn a_value_that_is_not_a_word_is_one_m108_and_the_other_overrides_apply() {
    let dir = tempdir().unwrap();
    // No `## When to Use`: M101, a warning by default, fires unless the
    // override beside the two bad values turns it off.
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Gardening facts\n",
    );
    write(
        dir.path(),
        ".crystalline.yaml",
        "verify:\n  rules:\n    E007: 1\n    E001: false\n    M101: off\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert!(
        report.issues.iter().all(|i| i.rule != "M101"),
        "the valid override still applies: {:#?}",
        report.issues
    );
    let m108: Vec<_> = report.issues.iter().filter(|i| i.rule == "M108").collect();
    let messages: Vec<&str> = m108.iter().map(|i| i.message.as_str()).collect();
    assert_eq!(m108.len(), 2, "{messages:#?}");
    assert!(messages.contains(&"E007: the value must be a word such as off, warning or error"));
    assert!(messages.contains(&"E001: the value must be a word such as off, warning or error"));
    assert!(
        messages.iter().all(|m| !m.contains("does not parse")),
        "the file parsed: {messages:#?}"
    );
    for issue in &m108 {
        let fix = issue.fix.as_deref().unwrap_or("");
        assert!(!fix.contains("YAML"), "no YAML-syntax hint here: {fix}");
    }
}

#[test]
fn strict_promotes_m108_and_a_typo_no_longer_skips_the_promotion() {
    let dir = tempdir().unwrap();
    // No `## When to Use`: M101, a Warning-default rule, fires.
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Gardening facts\n",
    );
    write(
        dir.path(),
        ".crystalline.yaml",
        "verify:\n  rules:\n    M101: warnig\n",
    );

    let strict = VerifyOptions {
        strict: true,
        ..Default::default()
    };
    let report = verify::verify_paths([dir.path()], &strict).unwrap();
    let m101 = report.issues.iter().find(|i| i.rule == "M101").unwrap();
    assert_eq!(
        m101.severity,
        Severity::Error,
        "a word verify does not know keeps the default, and --strict still promotes it"
    );
    let m108 = report.issues.iter().find(|i| i.rule == "M108").unwrap();
    assert_eq!(m108.severity, Severity::Error);
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn reporters_render_without_panicking() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "phobos.md",
        "---\ntype: engram\ntitle: Phobos\n---\n\nShort.\n",
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();

    let json = verify::to_json(&report);
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["version"], 1);
    assert!(parsed["issues"].is_array());

    let github = verify::to_github(&report);
    assert!(
        github.contains("::error") || github.contains("::warning") || github.contains("::notice")
    );

    let human = verify::render(Format::Human, &report, false);
    assert!(
        human.contains(" error, ") || human.contains(" errors, "),
        "{human}"
    );
}

#[test]
fn nonexistent_path_is_a_scan_error() {
    let err =
        verify::verify_paths(["/no/such/path/at/all"], &VerifyOptions::default()).unwrap_err();
    match err {
        verify::ScanError::NotFound(_) => {}
        other => panic!("expected NotFound, got {other:?}"),
    }
}

// --- Provisioning rules (M005, M104, M105, M106) and scan exclusion ----------

/// A structurally valid harbor MANIFEST whose `## Provisioning` section carries
/// `prov`, so a provisioning rule fires in isolation from the other M-rules.
fn manifest_with_provisioning(prov: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n\n## Provisioning\n\n{prov}"
    )
}

#[test]
fn invalid_provisioning_path_is_m005_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_with_provisioning("- skills: /abs\n"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m005 = report
        .issues
        .iter()
        .find(|i| i.rule == "M005")
        .expect("M005 present");
    assert_eq!(m005.severity, Severity::Error);
    assert_eq!(report.exit_code(), 1);

    // A valid in-root decl (its folder present) does not trigger M005.
    let ok = tempdir().unwrap();
    write(
        ok.path(),
        "MANIFEST.md",
        &manifest_with_provisioning("- skills: skills\n"),
    );
    std::fs::create_dir_all(ok.path().join("skills")).unwrap();
    let report = verify::verify_paths([ok.path()], &VerifyOptions::default()).unwrap();
    assert!(!report.issues.iter().any(|i| i.rule == "M005"));
}

#[test]
fn unknown_provisioning_type_is_m104_warning() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_with_provisioning("- prompts: ../prompts\n"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m104 = report
        .issues
        .iter()
        .find(|i| i.rule == "M104")
        .expect("M104 present");
    assert_eq!(m104.severity, Severity::Warning);
    assert!(m104.message.contains("prompts"), "{}", m104.message);
    assert_eq!(report.exit_code(), 0);

    // A known type does not trigger M104.
    let ok = tempdir().unwrap();
    write(
        ok.path(),
        "MANIFEST.md",
        &manifest_with_provisioning("- skills: ../skills\n"),
    );
    let report = verify::verify_paths([ok.path()], &VerifyOptions::default()).unwrap();
    assert!(!report.issues.iter().any(|i| i.rule == "M104"));
}

#[test]
fn missing_in_root_provisioning_folder_is_m105_warning() {
    // In-root decl whose folder is absent on disk: warns.
    let missing = tempdir().unwrap();
    write(
        missing.path(),
        "MANIFEST.md",
        &manifest_with_provisioning("- skills: skills\n"),
    );
    let report = verify::verify_paths([missing.path()], &VerifyOptions::default()).unwrap();
    let m105 = report
        .issues
        .iter()
        .find(|i| i.rule == "M105")
        .expect("M105 present");
    assert_eq!(m105.severity, Severity::Warning);
    assert!(m105.message.contains("skills"), "{}", m105.message);

    // The same decl with the folder present does not warn.
    let present = tempdir().unwrap();
    write(
        present.path(),
        "MANIFEST.md",
        &manifest_with_provisioning("- skills: skills\n"),
    );
    std::fs::create_dir_all(present.path().join("skills")).unwrap();
    let report = verify::verify_paths([present.path()], &VerifyOptions::default()).unwrap();
    assert!(!report.issues.iter().any(|i| i.rule == "M105"));

    // An out-of-root decl is never disk-checked, so a missing `../skills` does
    // not warn.
    let out = tempdir().unwrap();
    write(
        out.path(),
        "MANIFEST.md",
        &manifest_with_provisioning("- skills: ../skills\n"),
    );
    let report = verify::verify_paths([out.path()], &VerifyOptions::default()).unwrap();
    assert!(!report.issues.iter().any(|i| i.rule == "M105"));
}

#[test]
fn malformed_and_duplicate_provisioning_are_m106_warnings() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_with_provisioning(
            "- skills without a colon\n- skills: ../skills\n- skills: ../other\n",
        ),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m106: Vec<_> = report.issues.iter().filter(|i| i.rule == "M106").collect();
    assert_eq!(m106.len(), 2, "malformed + duplicate: {:#?}", report.issues);
    assert!(m106.iter().all(|i| i.severity == Severity::Warning));

    // A clean section triggers no M106.
    let ok = tempdir().unwrap();
    write(
        ok.path(),
        "MANIFEST.md",
        &manifest_with_provisioning("- skills: ../skills\n"),
    );
    let report = verify::verify_paths([ok.path()], &VerifyOptions::default()).unwrap();
    assert!(!report.issues.iter().any(|i| i.rule == "M106"));
}

#[test]
fn provisioned_in_root_folder_is_excluded_from_the_scan() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "MANIFEST.md",
        &manifest_with_provisioning("- skills: skills\n"),
    );
    // An artifact under the declared folder must not be scanned as an engram.
    write(
        root,
        "skills/tide-tables/SKILL.md",
        "---\ntype: skill\ntitle: Tide Tables\n---\n\n# Tide Tables\n",
    );
    // A sibling engram outside the folder is still collected.
    write(
        root,
        "notes/harbor-log.md",
        "---\ntype: engram\ntitle: Harbor Log\npermalink: notes/harbor-log\ntags:\n- log\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Harbor Log\n\nThe tide came in twice today, as it always does at this port.\n",
    );
    // A near-miss sibling whose name merely starts with `skills` is a normal
    // folder: exclusion matches whole path components, not string prefixes.
    write(
        root,
        "skills-tables/berth-notes.md",
        "---\ntype: engram\ntitle: Berth Notes\npermalink: skills-tables/berth-notes\ntags:\n- log\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Berth Notes\n\nBerth three is shallow at low tide and best avoided by deep keels.\n",
    );

    let report = verify::verify_paths([root], &VerifyOptions::default()).unwrap();
    // MANIFEST.md and both engrams are scanned; only the SKILL.md is pruned.
    assert_eq!(report.summary.files_scanned, 3, "{:#?}", report.issues);
    assert!(
        !report.issues.iter().any(|i| i.path.ends_with("SKILL.md")),
        "the excluded artifact must raise no issues: {:#?}",
        report.issues
    );
}

// --- Tag alias rule (M107) ---------------------------------------------------

/// A structurally valid harbor MANIFEST whose `## Tag Aliases` section carries
/// `aliases`, so the tag-alias rule fires in isolation from the other M-rules.
fn manifest_with_tag_aliases(aliases: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n\n## Tag Aliases\n\n{aliases}"
    )
}

#[test]
fn every_tag_alias_problem_kind_is_one_m107_warning() {
    // One bullet of each problem kind: malformed, self, duplicate,
    // non-canonical target and chained - five problems, five M107 warnings.
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_with_tag_aliases(
            "- no arrow\n- self -> self\n- dup -> one\n- dup -> two\n- old -> Bad_Target\n- x -> y\n- y -> z\n",
        ),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m107: Vec<_> = report.issues.iter().filter(|i| i.rule == "M107").collect();
    assert_eq!(m107.len(), 5, "one per problem: {:#?}", report.issues);
    assert!(m107.iter().all(|i| i.severity == Severity::Warning));
    assert!(
        m107.iter().all(|i| i.message.contains("## Tag Aliases")),
        "{m107:#?}"
    );
    // Warnings alone never fail the run.
    assert_eq!(report.exit_code(), 0);
}

#[test]
fn clean_tag_aliases_section_emits_no_m107() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_with_tag_aliases("- multi_word -> multi-word\n- old-name -> new-name\n"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert!(
        !report.issues.iter().any(|i| i.rule == "M107"),
        "{:#?}",
        report.issues
    );
    assert_eq!(report.exit_code(), 0);
}

#[test]
fn a_domain_whose_paths_differ_only_in_case_reports_e009() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Apex classes\n\n## When to Use\n\n- When asked about a class\n",
    );
    let engram = "---\ntype: engram\ntitle: Custom Header Module\npermalink: custom-header-module\ntags:\n- apex\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Custom Header Module\n\nThe header module the community pages render above every record list.\n";
    write(
        dir.path(),
        "Platform.Components.Common/CustomHeaderModule.md",
        engram,
    );
    write(
        dir.path(),
        "platform.components.common/CustomHeaderModule.md",
        engram,
    );

    // The pair this rule reports is exactly the pair a case-insensitive
    // filesystem cannot hold, so on macOS and Windows the second write landed
    // on the first file and there is nothing here to find. The rule's own
    // behaviour is pinned without a filesystem in `verify::format`'s unit
    // tests; this one adds the scanner and the reporter on the Linux legs of
    // CI, where the two paths really do coexist.
    if report_files(dir.path()) < 3 {
        eprintln!(
            "skipped: this filesystem is case-insensitive, so the colliding pair cannot be created"
        );
        return;
    }

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let e009: Vec<&verify::Issue> = report.issues.iter().filter(|i| i.rule == "E009").collect();
    assert_eq!(e009.len(), 1, "unexpected issues: {:#?}", report.issues);
    assert_eq!(e009[0].severity, Severity::Error);
    assert!(
        e009[0]
            .message
            .contains("Platform.Components.Common/CustomHeaderModule.md")
            && e009[0]
                .message
                .contains("platform.components.common/CustomHeaderModule.md"),
        "both paths must be named: {}",
        e009[0].message
    );
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn a_domain_with_no_case_collision_reports_no_e009() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Apex classes\n\n## When to Use\n\n- When asked about a class\n",
    );
    write(
        dir.path(),
        "Platform.Components.Common/CustomHeaderModule.md",
        "---\ntype: engram\ntitle: Custom Header Module\npermalink: custom-header-module\ntags:\n- apex\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Custom Header Module\n\nThe header module the community pages render above every record list.\n",
    );
    write(
        dir.path(),
        "Platform.Components.Utils/DateUtils.md",
        "---\ntype: engram\ntitle: Date Utils\npermalink: date-utils\ntags:\n- apex\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Date Utils\n\nDate arithmetic shared by the scheduling batch jobs.\n",
    );

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert!(
        report.issues.iter().all(|i| i.rule != "E009"),
        "unexpected issues: {:#?}",
        report.issues
    );
}

/// How many markdown files the scan actually finds under `root`, which on a
/// case-insensitive filesystem is fewer than were written.
fn report_files(root: &Path) -> usize {
    verify::verify_paths([root], &VerifyOptions::default())
        .unwrap()
        .summary
        .files_scanned
}

// --- The generated_indexes frontmatter switch (M006) -------------------------

/// A structurally valid harbor MANIFEST declaring `generated_indexes: value`,
/// so the switch's rule fires in isolation from the other M-rules.
fn manifest_declaring_indexes(value: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ngenerated_indexes: {value}\n---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n"
    )
}

#[test]
fn an_unrecognized_generated_indexes_value_is_m006_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_declaring_indexes("true"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m006 = report
        .issues
        .iter()
        .find(|i| i.rule == "M006")
        .expect("M006 present");
    assert_eq!(m006.severity, Severity::Error);
    assert!(m006.message.contains("generated_indexes: true"), "{m006:?}");
    // The finding says which way the value was read, since reading it the
    // other way is what a domain must never do by accident.
    let help = m006.fix.clone().expect("fix");
    assert!(help.contains("local"), "{help}");
    assert!(help.contains("shared"), "{help}");
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn both_recognized_generated_indexes_values_are_clean() {
    for value in ["local", "shared"] {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "MANIFEST.md",
            &manifest_declaring_indexes(value),
        );
        let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
        assert!(
            !report.issues.iter().any(|i| i.rule == "M006"),
            "`{value}` is a policy, not a finding: {:?}",
            report.issues
        );
    }
}

// --- The sharing frontmatter switch (M007) -----------------------------------

fn manifest_declaring_sharing(value: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\nsharing: {value}\n---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n"
    )
}

#[test]
fn an_unrecognized_sharing_value_is_m007_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_declaring_sharing("dirct"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m007 = report
        .issues
        .iter()
        .find(|i| i.rule == "M007")
        .expect("M007 present");
    assert_eq!(m007.severity, Severity::Error);
    assert_eq!(
        m007.message,
        "`sharing: dirct` is neither `proposal` nor `direct`"
    );
    assert_eq!(
        m007.fix.as_deref(),
        Some(
            "read as `proposal`, so shares still open a proposal for review; write `direct` to commit straight to the branch"
        )
    );
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn both_recognized_sharing_values_and_an_absent_key_are_clean() {
    for value in ["proposal", "direct"] {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "MANIFEST.md",
            &manifest_declaring_sharing(value),
        );
        let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
        assert!(
            !report.issues.iter().any(|i| i.rule == "M007"),
            "`{value}`: {:?}",
            report.issues
        );
    }
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_declaring_indexes("local"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert!(
        !report.issues.iter().any(|i| i.rule == "M007"),
        "absent: {:?}",
        report.issues
    );
}

// --- The domain_name declaration (M008) --------------------------------------

fn manifest_declaring_domain_name(value: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ndomain_name: {value}\n---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n"
    )
}

#[test]
fn an_invalid_domain_name_is_m008_error() {
    for (value, shown) in [("../up", "../up"), ("1.0", "1"), ("true", "true")] {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "MANIFEST.md",
            &manifest_declaring_domain_name(value),
        );
        let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
        let m008 = report
            .issues
            .iter()
            .find(|i| i.rule == "M008")
            .expect("M008 present");
        assert_eq!(m008.severity, Severity::Error, "{value}");
        assert!(
            m008.message
                .starts_with(&format!("`domain_name: {shown}` cannot name a domain")),
            "{}",
            m008.message
        );
        assert_eq!(
            m008.fix.as_deref(),
            Some(
                "ignored until fixed; write a quoted name of letters, digits, hyphens, underscores and dots, for example domain_name: 'platform'"
            )
        );
        assert_eq!(report.exit_code(), 1);
    }
}

#[test]
fn a_valid_or_absent_domain_name_is_clean() {
    for value in ["platform", "'1.0'", "eng.docs"] {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "MANIFEST.md",
            &manifest_declaring_domain_name(value),
        );
        let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
        assert!(
            !report.issues.iter().any(|i| i.rule == "M008"),
            "`{value}`: {:?}",
            report.issues
        );
    }
}

// --- The read_only frontmatter switch (M009) ---------------------------------

fn manifest_declaring_read_only(value: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\nread_only: {value}\n---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n"
    )
}

#[test]
fn an_unrecognized_read_only_value_is_m009_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_declaring_read_only("true"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m009 = report
        .issues
        .iter()
        .find(|i| i.rule == "M009")
        .expect("M009 present");
    assert_eq!(m009.severity, Severity::Error);
    assert_eq!(m009.message, "`read_only: true` is neither `off` nor `on`");
    assert_eq!(
        m009.fix.as_deref(),
        Some("read as `off`, so the domain still takes changes; write `on` to make it read-only")
    );
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn both_recognized_read_only_values_are_clean() {
    for value in ["off", "on"] {
        let dir = tempdir().unwrap();
        write(
            dir.path(),
            "MANIFEST.md",
            &manifest_declaring_read_only(value),
        );
        let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
        assert!(
            !report.issues.iter().any(|i| i.rule == "M009"),
            "`{value}`: {:?}",
            report.issues
        );
    }
}

// --- The team marker (M010) --------------------------------------------------

fn manifest_declaring_team(value: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\nteam: {value}\n---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n"
    )
}

#[test]
fn an_unrecognized_team_value_is_m010_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_declaring_team("gitlab"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m010 = report
        .issues
        .iter()
        .find(|i| i.rule == "M010")
        .expect("M010 present");
    assert_eq!(m010.severity, Severity::Error);
    assert_eq!(m010.message, "`team: gitlab` is not `github`");
    assert_eq!(
        m010.fix.as_deref(),
        Some(
            "read as absent, so this domain is not treated as a team domain; write `team: github`, or remove the line and the next share from an instance connected to the domain adds it"
        )
    );
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn the_github_team_marker_and_an_absent_one_are_clean() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_declaring_team("github"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert!(
        !report.issues.iter().any(|i| i.rule == "M010"),
        "{:?}",
        report.issues
    );
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_declaring_read_only("off"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert!(
        !report.issues.iter().any(|i| i.rule == "M010"),
        "{:?}",
        report.issues
    );
}

// --- The evolve home (M013) -------------------------------------------------

fn manifest_declaring_evolve_home(value: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\nevolve_home: {value}\n---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n"
    )
}

#[test]
fn an_evolve_home_that_is_no_server_address_is_m013_error() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &manifest_declaring_evolve_home("https://kb.example.com/"),
    );
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let m013 = report
        .issues
        .iter()
        .find(|i| i.rule == "M013")
        .expect("M013 present");
    assert_eq!(m013.severity, Severity::Error);
    assert!(
        m013.message.starts_with(
            "`evolve_home: https://kb.example.com/` cannot be the home of this domain's scheduled evolve: "
        ),
        "{}",
        m013.message
    );
    assert_eq!(
        m013.fix.as_deref(),
        Some(
            "read as absent, so every clone of this team domain may run a scheduled evolve; remove the line, and the next scheduled evolve run at the team server fills it in"
        )
    );
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn a_valid_evolve_home_and_an_absent_one_are_clean() {
    for manifest in [
        manifest_declaring_evolve_home("https://kb.example.com"),
        manifest_declaring_team("github"),
    ] {
        let dir = tempdir().unwrap();
        write(dir.path(), "MANIFEST.md", &manifest);
        let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
        assert!(
            !report.issues.iter().any(|i| i.rule == "M013"),
            "{:?}",
            report.issues
        );
    }
}

#[test]
fn a_provisioning_value_that_is_neither_word_is_m014_error() {
    let manifest = |value: &str| {
        manifest_declaring_team("github").replace("team: github", &format!("provisioning: {value}"))
    };
    let m014 = |value: &str| {
        let dir = tempdir().unwrap();
        write(dir.path(), "MANIFEST.md", &manifest(value));
        verify::verify_paths([dir.path()], &VerifyOptions::default())
            .unwrap()
            .issues
            .into_iter()
            .find(|i| i.rule == "M014")
    };
    let issue = m014("force").expect("M014 present");
    assert_eq!(issue.severity, Severity::Error);
    assert_eq!(
        issue.message,
        "`provisioning: force` is neither `ask` nor `allow`"
    );
    assert_eq!(
        issue.fix.as_deref(),
        Some(
            "read as `ask`, so nothing installs until each person decides; write `allow` to allow what the domain ships for everybody who made no decision"
        )
    );
    assert!(m014("ask").is_none());
    assert!(m014("allow").is_none());
}

/// The MANIFEST issue 91 left behind: `## When to Use` twice, the first one
/// empty, which is the one routing reads.
const DOUBLED_MANIFEST: &str = "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Facts about the solar system\n\n## When to Use\n\n## When to Use\n\n- When asked about moons or planets\n";

#[test]
fn the_manifest_rules_over_one_text_find_what_validate_finds() {
    let found =
        verify::check_manifest_source(Path::new("MANIFEST.md"), DOUBLED_MANIFEST, None, None);
    let mut rules: Vec<&str> = found.iter().map(|i| i.rule).collect();
    rules.sort_unstable();
    // The empty first section (an error, and the routing fallback warning)
    // and the doubled heading, pointed at the second one's line.
    assert_eq!(rules, ["M004", "M101", "M103"], "{found:#?}");
    let m004 = found.iter().find(|i| i.rule == "M004").unwrap();
    assert_eq!(m004.severity, Severity::Error);
    let m103 = found.iter().find(|i| i.rule == "M103").unwrap();
    assert_eq!(m103.severity, Severity::Warning);
    assert_eq!(m103.line, Some(17));

    // The same text as a scanned domain draws the same M findings from
    // validate, because both run one body of rules.
    let dir = tempdir().unwrap();
    write(dir.path(), "MANIFEST.md", DOUBLED_MANIFEST);
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let mut scanned: Vec<(&str, Option<usize>)> = report
        .issues
        .iter()
        .filter(|i| i.rule.starts_with('M'))
        .map(|i| (i.rule, i.line))
        .collect();
    scanned.sort_unstable();
    let mut direct: Vec<(&str, Option<usize>)> = found.iter().map(|i| (i.rule, i.line)).collect();
    direct.sort_unstable();
    assert_eq!(scanned, direct);
}

#[test]
fn a_clean_or_unparseable_manifest_text_draws_nothing() {
    let clean = DOUBLED_MANIFEST.replacen("## When to Use\n\n## When to Use", "## When to Use", 1);
    assert!(verify::check_manifest_source(Path::new("MANIFEST.md"), &clean, None, None).is_empty());
    // A parse failure is the format rules' finding, not a MANIFEST one.
    assert!(
        verify::check_manifest_source(Path::new("MANIFEST.md"), "---\n: [\n---\n", None, None)
            .is_empty()
    );
}

#[test]
fn the_manifest_rules_over_one_text_honour_the_domains_overrides() {
    let config = crystalline_core::config::VerifyConfig {
        rules: [("M103".to_string(), "off".to_string())]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let found = verify::check_manifest_source(
        Path::new("MANIFEST.md"),
        DOUBLED_MANIFEST,
        None,
        Some(&config),
    );
    assert!(found.iter().all(|i| i.rule != "M103"), "{found:#?}");
    assert!(found.iter().any(|i| i.rule == "M004"), "{found:#?}");
}

#[test]
fn cross_domain_links_resolve_against_the_manifest_domain_name() {
    // `a-knowledge/` declares `domain_name: a`, so offline verify must judge
    // cross-domain links against `a`, not the folder name: `[[a:runbook]]`
    // resolves cleanly, while `[[a-knowledge:runbook]]` now names a domain
    // outside the scan set (L006, informational) rather than the domain
    // itself (which would be L001, a broken link within a known domain).
    let dir = tempdir().unwrap();
    let a = dir.path().join("a-knowledge");
    let b = dir.path().join("b");
    write(
        &a,
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\ndomain_name: a\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n",
    );
    write(
        &a,
        "runbook.md",
        "---\ntype: engram\ntitle: Runbook\npermalink: runbook\ntags:\n- ops\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Runbook\n\nSome runbook content that is long enough to pass the quality checks.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );
    write(
        &b,
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n",
    );
    write(
        &b,
        "linker.md",
        "---\ntype: engram\ntitle: Linker\npermalink: linker\ntags:\n- ops\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Linker\n\nSee [[a:runbook]] and [[a-knowledge:runbook]] for details on this thing.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );

    let report =
        verify::verify_paths([a.as_path(), b.as_path()], &VerifyOptions::default()).unwrap();

    let link_issues: Vec<_> = report
        .issues
        .iter()
        .filter(|i| i.rule == "L001" || i.rule == "L006")
        .collect();
    assert_eq!(
        link_issues.len(),
        1,
        "expected exactly one link issue: {:#?}",
        report.issues
    );
    let issue = link_issues[0];
    assert_eq!(issue.rule, "L006");
    assert_eq!(
        issue.message,
        "link references domain `a-knowledge`, which is outside the scan set"
    );
}

#[test]
fn a_link_with_display_text_is_checked_by_its_target() {
    let dir = tempdir().unwrap();
    let manifest = "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n";
    let docs = dir.path().join("docs");
    write(&docs, "MANIFEST.md", manifest);
    write(
        &docs,
        "runbook.md",
        "---\ntype: engram\ntitle: Incident Runbook\npermalink: runbook\ntags:\n- ops\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Incident Runbook\n\nSteps for the on-call engineer when the pager goes off at night.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );
    write(
        &docs,
        "linker.md",
        "---\ntype: engram\ntitle: Linker\npermalink: linker\ntags:\n- ops\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Linker\n\nSee [[Incident Runbook|the runbook]] and [[Nowhere At All|boo]] for the details here.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );

    let report = verify::verify_paths([docs.as_path()], &VerifyOptions::default()).unwrap();
    let l001: Vec<&str> = report
        .issues
        .iter()
        .filter(|i| i.rule == "L001")
        .map(|i| i.message.as_str())
        .collect();
    assert_eq!(
        l001,
        vec!["broken wikilink to `Nowhere At All`"],
        "{:#?}",
        report.issues
    );
}

#[test]
fn a_bare_link_to_another_domains_title_names_the_prefixed_link() {
    let dir = tempdir().unwrap();
    let manifest = "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n";
    let ops = dir.path().join("ops");
    let docs = dir.path().join("docs");
    write(&ops, "MANIFEST.md", manifest);
    write(&docs, "MANIFEST.md", manifest);
    write(
        &ops,
        "runbook.md",
        "---\ntype: engram\ntitle: Incident Runbook\npermalink: runbook\ntags:\n- ops\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Incident Runbook\n\nSteps for the on-call engineer when the pager goes off at night.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );
    write(
        &docs,
        "linker.md",
        "---\ntype: engram\ntitle: Linker\npermalink: linker\ntags:\n- ops\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Linker\n\nSee [[Incident Runbook]] and [[Nowhere At All]] for the details here.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );

    let report =
        verify::verify_paths([ops.as_path(), docs.as_path()], &VerifyOptions::default()).unwrap();
    let mut l001: Vec<&str> = report
        .issues
        .iter()
        .filter(|i| i.rule == "L001")
        .map(|i| i.message.as_str())
        .collect();
    l001.sort_unstable();
    assert_eq!(
        l001,
        vec![
            "broken wikilink to `Incident Runbook` (found in `ops`, link it as `[[ops:Incident Runbook]]`)",
            "broken wikilink to `Nowhere At All`",
        ],
        "{:#?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .filter(|i| i.rule == "L001")
            .all(|i| i.severity == Severity::Warning)
    );
}

/// A relative link to another engram's file is judged by the path it lands
/// on, not as a title: a link to a file that is there is sound whatever the
/// target's permalink, a link to a file that is not there is broken, and a
/// link to the file itself is a self-link.
#[test]
fn a_relative_link_is_checked_against_the_files_of_the_domain() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("plant");
    let fm = |title: &str, permalink: &str| {
        format!(
            "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n- plant\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# {title}\n\n"
        )
    };
    write(
        &root,
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n",
    );
    write(
        &root,
        "overview.md",
        &format!(
            "{}The plant at a glance, with pumps and valves in it.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
            fm("Overview", "start-here")
        ),
    );
    write(
        &root,
        "pumps/p-12.md",
        &format!(
            "{}- part_of [Overview](../overview.md)\n\nSee [gone](../gone.md) and [me](p-12.md) and [out](../../x.md).\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
            fm("P-12", "kit/pump-twelve")
        ),
    );
    let report = verify::verify_paths([root.as_path()], &VerifyOptions::default()).unwrap();
    let mut links: Vec<(&str, &str)> = report
        .issues
        .iter()
        .filter(|i| i.rule.starts_with('L'))
        .map(|i| (i.rule, i.message.as_str()))
        .collect();
    links.sort_unstable();
    assert_eq!(
        links,
        vec![
            ("L001", "broken link to `../../x.md`"),
            ("L001", "broken link to `../gone.md`"),
            ("L004", "self-link to `p-12.md`"),
        ],
        "{:#?}",
        report.issues
    );
}

/// A link back to a folder's `index.md` or `log.md`, the files Crystalline
/// keeps in every folder, is sound: no L001, whether the file is there yet or
/// not.
#[test]
fn a_relative_link_to_a_folders_index_or_log_is_not_broken() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("plant");
    write(
        &root,
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n",
    );
    write(&root, "guides/index.md", "# guides\n");
    write(
        &root,
        "guides/a.md",
        "---\ntype: engram\ntitle: A\npermalink: guides/a\ntags:\n- plant\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# A\n\nBack to [the folder](index.md), [the top](../index.md) and [the log](log.md).\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );
    let report = verify::verify_paths([root.as_path()], &VerifyOptions::default()).unwrap();
    let links: Vec<(&str, &str)> = report
        .issues
        .iter()
        .filter(|i| i.rule.starts_with('L'))
        .map(|i| (i.rule, i.message.as_str()))
        .collect();
    assert!(links.is_empty(), "{:#?}", report.issues);
}

/// A wikilink spelled as another domain's file path, `[[ops:pumps/p.md]]`,
/// binds by that path in the named domain, as the index binds it: a path that
/// is there is sound, one that is not is broken. A wikilink to a folder's
/// `index.md` or `log.md` is never broken.
#[test]
fn a_prefixed_path_wikilink_is_checked_against_the_named_domains_files() {
    let dir = tempdir().unwrap();
    let fm = |title: &str, permalink: &str| {
        format!(
            "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n- plant\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# {title}\n\n"
        )
    };
    let manifest = "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n";
    let ops = dir.path().join("ops");
    let plant = dir.path().join("plant");
    write(&ops, "MANIFEST.md", manifest);
    write(&plant, "MANIFEST.md", manifest);
    write(
        &ops,
        "pumps/p.md",
        &format!(
            "{}The pump, with a motor and a seal in it.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
            fm("P", "kit/p")
        ),
    );
    write(
        &plant,
        "a.md",
        &format!(
            "{}See [[ops:pumps/p.md|the pump]], [[ops:pumps/gone.md]], [[guides/index.md]] and [[log.md]].\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
            fm("A", "a")
        ),
    );
    let report =
        verify::verify_paths([ops.as_path(), plant.as_path()], &VerifyOptions::default()).unwrap();
    let links: Vec<(&str, &str)> = report
        .issues
        .iter()
        .filter(|i| i.rule.starts_with('L'))
        .map(|i| (i.rule, i.message.as_str()))
        .collect();
    assert_eq!(links.len(), 1, "{:#?}", report.issues);
    assert_eq!(links[0].0, "L001", "{:#?}", report.issues);
    assert!(
        links[0].1.contains("ops:pumps/gone.md"),
        "{:#?}",
        report.issues
    );
}

/// A wikilink spelled as a file path, `[[pumps/p-12.md]]`, binds by that
/// path in the index, so verify judges it by the files of the domain too: a
/// path that is there is sound, a path that is not is broken.
#[test]
fn a_wikilink_spelled_as_a_path_is_checked_against_the_files_of_the_domain() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("plant");
    let fm = |title: &str, permalink: &str| {
        format!(
            "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n- plant\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# {title}\n\n"
        )
    };
    write(
        &root,
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n",
    );
    write(
        &root,
        "pumps/p-12.md",
        &format!(
            "{}The big pump, with a motor and a seal in it.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
            fm("P-12", "kit/pump-twelve")
        ),
    );
    write(
        &root,
        "overview.md",
        &format!(
            "{}- has_part [[pumps/p-12.md]]\n\nSee [[pumps/p-12.md]] and [[pumps/gone.md]] and [[Pumps/P-12.md]].\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
            fm("Overview", "start-here")
        ),
    );
    let report = verify::verify_paths([root.as_path()], &VerifyOptions::default()).unwrap();
    let links: Vec<(&str, &str)> = report
        .issues
        .iter()
        .filter(|i| i.rule.starts_with('L'))
        .map(|i| (i.rule, i.message.as_str()))
        .collect();
    // A path is compared exactly, case included, as the index compares it.
    assert_eq!(links.len(), 2, "{:#?}", report.issues);
    assert!(
        links.iter().all(|(rule, _)| *rule == "L001"),
        "{:#?}",
        report.issues
    );
    assert!(links[0].1.contains("pumps/gone.md"), "{:#?}", report.issues);
    assert!(links[1].1.contains("Pumps/P-12.md"), "{:#?}", report.issues);
}

/// A file that is not UTF-8 is reported under the encoding rule, `E006`, and
/// the rest of the domain is still verified: it never aborts the scan.
#[test]
fn a_file_that_is_not_utf8_is_an_e006_error_and_the_scan_goes_on() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n## Scope\n\n- Encoding facts\n\n## When to Use\n\n- When asked about encodings\n",
    );
    fs::write(
        dir.path().join("latin1.md"),
        b"---\ntype: engram\ntitle: Latin\npermalink: latin\ntags:\n- t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\nCaf\xe9 au lait.\n",
    )
    .unwrap();

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let e006 = report
        .issues
        .iter()
        .find(|i| i.rule == "E006" && i.path.ends_with("latin1.md"))
        .expect("E006 present");
    assert_eq!(e006.severity, Severity::Error);
    assert!(e006.message.contains("not valid UTF-8"), "{}", e006.message);
    assert_eq!(e006.line, Some(11));
    assert_eq!(report.summary.files_scanned, 2);
}

// --- Team repository rules (M011, M012, M109) --------------------------------

fn team_manifest(lines: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\n{lines}---\n\n## Scope\n\n- Charts of the harbor\n\n## When to Use\n\n- When asked about the harbor\n"
    )
}

fn team_options() -> VerifyOptions {
    VerifyOptions {
        team_repository: true,
        ..VerifyOptions::default()
    }
}

fn rules_of(report: &verify::VerifyReport, rule: &str) -> Vec<verify::Issue> {
    report
        .issues
        .iter()
        .filter(|i| i.rule == rule)
        .cloned()
        .collect()
}

const M012_WHY: &str = "In a team repository the Reflection lives only at its home, the team server, and is backed up to the crystalline/reflections branch, never to the shared branch. Its pages and threads can hold comments from people who may not read the engrams. Remove these files from this branch, and switch Reflection on at the team server in the domain policies instead.";

#[test]
fn plain_verify_runs_no_team_repository_rule() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &team_manifest("reflection: on\n"),
    );
    write(dir.path(), "reflections/page.md", "# Page\n");
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    for rule in ["M011", "M012", "M109"] {
        assert!(
            rules_of(&report, rule).is_empty(),
            "{rule}: {:#?}",
            report.issues
        );
    }
}

#[test]
fn reflection_on_without_a_home_is_m011_in_a_team_repository() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &team_manifest("team: github\nreflection: on\n"),
    );
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    let m011 = rules_of(&report, "M011");
    assert_eq!(m011.len(), 1, "{:#?}", report.issues);
    assert_eq!(m011[0].severity, Severity::Error);
    assert!(m011[0].path.ends_with("MANIFEST.md"));
    assert_eq!(
        m011[0].message,
        "The MANIFEST says `reflection: on` and has no `reflection_home`. In a team repository the Reflection lives only at its home, the team server, which fills in `reflection_home` when Reflection is switched on there. Without a home, any clone of this repository can keep its own Reflection and push its pages and threads to the shared branch. Set `reflection` back to `off`, or switch Reflection on at the team server in the domain policies, so the home is filled in."
    );
    assert_eq!(m011[0].fix, None, "the message says what to do");
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn a_home_that_is_not_a_server_address_is_m011_too() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &team_manifest("team: github\nreflection: on\nreflection_home: team.example.com\n"),
    );
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    let m011 = rules_of(&report, "M011");
    assert_eq!(m011.len(), 1, "{:#?}", report.issues);
    assert!(
        m011[0].message.starts_with(
            "The MANIFEST says `reflection: on`, and its `reflection_home` cannot be a home: `team.example.com` is not a server address"
        ),
        "{}",
        m011[0].message
    );

    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &team_manifest("team: github\nreflection: on\nreflection_home: https://team.example.com\n"),
    );
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    assert!(rules_of(&report, "M011").is_empty(), "{:#?}", report.issues);
}

#[test]
fn files_under_reflections_while_reflection_is_on_are_one_m012() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &team_manifest("team: github\nreflection: on\nreflection_home: https://team.example.com\n"),
    );
    write(dir.path(), "reflections/PACT.md", "# Pact\n");
    write(dir.path(), "reflections/guides/setup.md", "# Setup\n");
    write(dir.path(), "reflections/assets/deck.png", "png");
    write(
        dir.path(),
        "reflections/.reflected/guides/setup.md",
        "# Setup\n",
    );
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    let m012 = rules_of(&report, "M012");
    assert_eq!(
        m012.len(),
        1,
        "one finding for the folder: {:#?}",
        report.issues
    );
    assert_eq!(m012[0].severity, Severity::Error);
    assert!(
        m012[0]
            .path
            .ends_with("reflections/.reflected/guides/setup.md"),
        "the annotation points at the first file: {:?}",
        m012[0].path
    );
    assert_eq!(
        m012[0].message,
        format!(
            "The MANIFEST says `reflection: on`, and this branch holds 4 files under reflections/: reflections/.reflected/guides/setup.md, reflections/PACT.md, reflections/assets/deck.png, reflections/guides/setup.md. {M012_WHY}"
        )
    );
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn m012_reads_the_folder_in_any_letter_case_and_caps_the_list() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &team_manifest("team: github\nreflection: on\nreflection_home: https://team.example.com\n"),
    );
    for n in 0..25 {
        write(
            dir.path(),
            &format!("Reflections/page-{n:02}.md"),
            "# Page\n",
        );
    }
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    let m012 = rules_of(&report, "M012");
    assert_eq!(m012.len(), 1, "{:#?}", report.issues);
    let message = &m012[0].message;
    assert!(
        message.starts_with(
            "The MANIFEST says `reflection: on`, and this branch holds 25 files under reflections/: Reflections/page-00.md, "
        ),
        "{message}"
    );
    assert!(
        message.contains("Reflections/page-19.md and 5 more. In a team repository"),
        "{message}"
    );
    assert!(!message.contains("page-20"), "{message}");
}

#[test]
fn with_reflection_off_the_reflections_folder_is_ordinary_content() {
    let dir = tempdir().unwrap();
    write(dir.path(), "MANIFEST.md", &team_manifest("team: github\n"));
    write(
        dir.path(),
        "reflections/notes.md",
        "---\ntype: engram\ntitle: Notes\npermalink: reflections/notes\ntags:\n- harbor\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Notes\n\nTide tables for the harbor.\n",
    );
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    for rule in ["M011", "M012", "M109"] {
        assert!(
            rules_of(&report, rule).is_empty(),
            "{rule}: {:#?}",
            report.issues
        );
    }
}

#[test]
fn a_missing_team_marker_is_an_m109_warning() {
    let dir = tempdir().unwrap();
    write(dir.path(), "MANIFEST.md", &team_manifest(""));
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    let m109 = rules_of(&report, "M109");
    assert_eq!(m109.len(), 1, "{:#?}", report.issues);
    assert_eq!(m109[0].severity, Severity::Warning);
    assert_eq!(
        m109[0].message,
        "The MANIFEST has no `team: github` line. The line marks this repository as a team domain, so Crystalline refuses to switch Reflection on in a clone that is not connected to the team. Share once from an instance connected to the domain: the share adds the line. On a domain that reviews changes, the share's proposal adds it, and the line arrives here when the team merges that proposal."
    );
    assert_eq!(report.exit_code(), 0, "a warning alone does not fail");

    let strict = VerifyOptions {
        strict: true,
        ..team_options()
    };
    let report = verify::verify_paths([dir.path()], &strict).unwrap();
    assert_eq!(rules_of(&report, "M109")[0].severity, Severity::Error);

    // An unknown value marks nothing, so in a team repository it is a
    // missing marker too, beside M010's error about the value itself.
    let dir = tempdir().unwrap();
    write(dir.path(), "MANIFEST.md", &team_manifest("team: GitHub\n"));
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    let m109 = rules_of(&report, "M109");
    assert_eq!(m109.len(), 1, "{:#?}", report.issues);
    assert_eq!(
        m109[0].message,
        "The MANIFEST says `team: GitHub`, and only `team: github` marks this repository as a team domain, so Crystalline refuses to switch Reflection on in a clone that is not connected to the team. Write `team: github` instead."
    );
    assert_eq!(rules_of(&report, "M010").len(), 1);
}

/// A pull request cannot disarm the marker by misspelling it and turning
/// M010 off in the same change: in a team repository M010 ignores the
/// domain's settings like the team rules do, and M109 still warns. Plain
/// verify keeps honouring the override.
#[test]
fn a_misspelled_marker_cannot_be_silenced_in_a_team_repository() {
    let dir = tempdir().unwrap();
    write(dir.path(), "MANIFEST.md", &team_manifest("team: GitHub\n"));
    write(
        dir.path(),
        ".crystalline.yaml",
        "verify:\n  rules:\n    M010: off\n",
    );
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    let m010 = rules_of(&report, "M010");
    assert_eq!(m010.len(), 1, "{:#?}", report.issues);
    assert_eq!(m010[0].severity, Severity::Error);
    assert_eq!(rules_of(&report, "M109").len(), 1, "{:#?}", report.issues);
    assert_eq!(report.exit_code(), 1);

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    assert!(rules_of(&report, "M010").is_empty(), "{:#?}", report.issues);
}

/// The guard cannot be switched off from inside the repository it guards:
/// a `.crystalline.yaml` in the same pull request could otherwise set the
/// rules `off`.
#[test]
fn the_domains_own_settings_cannot_turn_the_team_rules_off() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        &team_manifest("reflection: on\n"),
    );
    write(dir.path(), "reflections/page.md", "# Page\n");
    write(
        dir.path(),
        ".crystalline.yaml",
        "verify:\n  rules:\n    M011: off\n    M012: info\n    M109: off\n",
    );
    let report = verify::verify_paths([dir.path()], &team_options()).unwrap();
    assert_eq!(rules_of(&report, "M011")[0].severity, Severity::Error);
    assert_eq!(rules_of(&report, "M012")[0].severity, Severity::Error);
    assert_eq!(rules_of(&report, "M109")[0].severity, Severity::Warning);
}

/// A link counts as present under `reflections/`, whatever it points at, and
/// so does a `reflections` folder that is itself a link: git keeps links as
/// they are, so a pushed link is a pushed Reflection path either way.
#[cfg(unix)]
#[test]
fn m012_counts_links_under_the_folder_and_a_linked_folder() {
    let dir = tempdir().unwrap();
    let outside = tempdir().unwrap();
    write(outside.path(), "page.md", "# Page\n");
    let manifest =
        team_manifest("team: github\nreflection: on\nreflection_home: https://team.example.com\n");

    let root = dir.path().join("linked-files");
    write(&root, "MANIFEST.md", &manifest);
    write(&root, "reflections/PACT.md", "# Pact\n");
    std::os::unix::fs::symlink(
        outside.path().join("page.md"),
        root.join("reflections/page.md"),
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("reflections/elsewhere")).unwrap();
    let report = verify::verify_paths([&root], &team_options()).unwrap();
    let m012 = rules_of(&report, "M012");
    assert_eq!(m012.len(), 1, "{:#?}", report.issues);
    assert!(
        m012[0].message.contains(
            "holds 3 files under reflections/: reflections/PACT.md, reflections/elsewhere, reflections/page.md."
        ),
        "{}",
        m012[0].message
    );

    let root = dir.path().join("linked-folder");
    write(&root, "MANIFEST.md", &manifest);
    std::os::unix::fs::symlink(outside.path(), root.join("reflections")).unwrap();
    let report = verify::verify_paths([&root], &team_options()).unwrap();
    let m012 = rules_of(&report, "M012");
    assert_eq!(m012.len(), 1, "{:#?}", report.issues);
    assert!(
        m012[0]
            .message
            .contains("holds 1 file under reflections/: reflections."),
        "{}",
        m012[0].message
    );
}

/// One engram body inside a clean domain, plus any extra files, and the L007
/// messages verify reports for it.
fn l007_messages(
    extra: &[&str],
    engram_path: &str,
    body: &str,
    config: Option<&str>,
) -> Vec<String> {
    let dir = tempdir().unwrap();
    let root = dir.path().join("plant");
    write(&root, "MANIFEST.md", CLEAN_MANIFEST);
    if let Some(config) = config {
        write(&root, ".crystalline.yaml", config);
    }
    for rel in extra {
        write(&root, rel, "data");
    }
    write(
        &root,
        engram_path,
        &format!(
            "---\ntype: engram\ntitle: Pump\npermalink: pump\ntags:\n- plant\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Pump\n\n{body}\n\nA second paragraph of prose, so the body clears the minimum line count.\n"
        ),
    );
    let report = verify::verify_paths([root.as_path()], &VerifyOptions::default()).unwrap();
    report
        .issues
        .iter()
        .filter(|i| i.rule == "L007")
        .map(|i| format!("{:?} {}", i.severity, i.message))
        .collect()
}

#[test]
fn a_link_to_a_file_the_domain_does_not_have_is_an_l007_warning() {
    let got = l007_messages(
        &[],
        "pump.md",
        "Raw data: [dump](pump.assets/attachment-1.bin) and ![plan](img/plan.png).",
        None,
    );
    assert_eq!(
        got,
        vec![
            "Warning `pump.md` links to `pump.assets/attachment-1.bin`, but the domain has no such file. Add the file, or fix or remove the link.",
            "Warning `pump.md` links to `img/plan.png`, but the domain has no such file. Add the file, or fix or remove the link.",
        ]
    );
}

#[test]
fn a_link_to_a_file_the_domain_has_is_sound() {
    let got = l007_messages(
        &["pump.assets/attachment-1.bin", "sub/up.pdf", "my file.png"],
        "sub/pump.md",
        "[a](../pump.assets/attachment-1.bin) [b](up.pdf) ![c](<../my file.png>) ![d](../my%20file.png)",
        None,
    );
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn l007_resolves_dot_dot_from_the_engrams_folder_and_never_leaves_the_domain() {
    let got = l007_messages(
        &["pump.bin"],
        "sub/pump.md",
        "[x](pump.bin) [y](../../outside.bin)",
        None,
    );
    assert_eq!(
        got,
        vec![
            "Warning `sub/pump.md` links to `pump.bin`, but the domain has no such file. Add the file, or fix or remove the link.",
            "Warning `sub/pump.md` links to `../../outside.bin`, but the domain has no such file. Add the file, or fix or remove the link.",
        ]
    );
}

#[test]
fn l007_ignores_urls_anchors_queries_code_fences_and_markdown_targets() {
    let body = "[a](https://example.com/x.bin) [b](crystalline://plant/pump) [c](#top) \
[d](mailto:me@example.com) [e](/abs/x.bin) [f](x.bin?raw=1) [g](x.bin#part) `[h](code.bin)`\n\n\
```\n[i](fenced.bin)\n```\n\n[j](gone.md) [k](index.md)";
    let got = l007_messages(&[], "pump.md", body, None);
    // Only the fragment link lands on a path: `x.bin` is missing.
    assert_eq!(
        got,
        vec![
            "Warning `pump.md` links to `x.bin`, but the domain has no such file. Add the file, or fix or remove the link."
        ]
    );
}

/// A link to a skill's markdown file is a link to a file, never a note: no
/// `L001` either way, and `L007` when the file is missing, naming it.
#[test]
fn a_link_to_a_skill_markdown_file_is_no_l001() {
    let body = "See [guide](../assets/skills/n/references/guide.md).";
    let present = rule_messages(
        &["assets/skills/n/references/guide.md"],
        "agent-skills/n.md",
        body,
    );
    assert!(present.is_empty(), "{present:?}");

    let missing = rule_messages(&[], "agent-skills/n.md", body);
    assert_eq!(
        missing,
        vec![
            "L007 Warning `agent-skills/n.md` links to `../assets/skills/n/references/guide.md`, but the domain has no such file. Add the file, or fix or remove the link."
        ]
    );
}

/// Whether the temporary folder's disk folds letter case.
fn disk_folds_case() -> bool {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("probe"), "").unwrap();
    dir.path().join("PROBE").exists()
}

/// [`l007_messages`] for both link rules, `L001` and `L007`, each message
/// led by its rule.
fn rule_messages(extra: &[&str], engram_path: &str, body: &str) -> Vec<String> {
    let dir = tempdir().unwrap();
    let root = dir.path().join("plant");
    write(&root, "MANIFEST.md", CLEAN_MANIFEST);
    for rel in extra {
        write(&root, rel, "data");
    }
    write(
        &root,
        engram_path,
        &format!(
            "---\ntype: engram\ntitle: Pump\npermalink: pump\ntags:\n- plant\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Pump\n\n{body}\n\nA second paragraph of prose, so the body clears the minimum line count.\n"
        ),
    );
    let report = verify::verify_paths([root.as_path()], &VerifyOptions::default()).unwrap();
    report
        .issues
        .iter()
        .filter(|i| i.rule == "L001" || i.rule == "L007")
        .map(|i| format!("{} {:?} {}", i.rule, i.severity, i.message))
        .collect()
}

#[test]
fn l007_follows_the_domains_severity_override() {
    let off = l007_messages(
        &[],
        "pump.md",
        "[a](gone.bin)",
        Some("verify:\n  rules:\n    L007: off\n"),
    );
    assert!(off.is_empty(), "{off:?}");
    let error = l007_messages(
        &[],
        "pump.md",
        "[a](gone.bin)",
        Some("verify:\n  rules:\n    L007: error\n"),
    );
    assert!(error[0].starts_with("Error "), "{error:?}");
}

#[test]
fn a_heading_fragment_is_checked_by_its_target_and_quoted_with_it() {
    let dir = tempdir().unwrap();
    let manifest = "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n";
    let notes = dir.path().join("notes");
    write(&notes, "MANIFEST.md", manifest);
    write(
        &notes,
        "b.md",
        "---\ntype: engram\ntitle: B\npermalink: b\ntags:\n- ops\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# B\n\n## Setup\n\nSteps for the on-call engineer when the pager goes off at night.\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );
    write(
        &notes,
        "linker.md",
        "---\ntype: engram\ntitle: Linker\npermalink: linker\ntags:\n- ops\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Linker\n\nSee [[b#setup]] and [[ghost#x]] for the details here, and [[linker#more]] below.\n\nAlso crystalline://notes/b#setup and crystalline://notes/ghost#x for more.\n\n## More\n\nThe rest.\n",
    );

    let report = verify::verify_paths([notes.as_path()], &VerifyOptions::default()).unwrap();
    let messages = |rule: &str| -> Vec<String> {
        report
            .issues
            .iter()
            .filter(|i| i.rule == rule)
            .map(|i| i.message.clone())
            .collect()
    };
    assert_eq!(
        messages("L001"),
        vec!["broken wikilink to `ghost#x`".to_string()],
        "{:#?}",
        report.issues
    );
    assert_eq!(
        messages("L005"),
        vec!["broken crystalline:// URL: `crystalline://notes/ghost#x`".to_string()],
        "{:#?}",
        report.issues
    );
    // A link to a heading of the engram itself is no self-link.
    assert!(messages("L004").is_empty(), "{:#?}", report.issues);
}

/// `open` is in the recommended status set, so verify notes nothing about
/// it; a word outside the set still draws the `T002` note.
#[test]
fn an_open_status_draws_no_t002() {
    let dir = tempdir().unwrap();
    for (name, status) in [("open-question", "open"), ("odd", "pondering")] {
        write(
            dir.path(),
            &format!("{name}.md"),
            &format!(
                "---\ntype: engram\ntitle: {name}\npermalink: {name}\ntags:\n- moons\nstatus: {status}\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# {name}\n\nWhich of the two small moons of Mars formed first is not known.\nBoth may be captured asteroids, or debris from one impact.\n"
            ),
        );
    }
    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let t002: Vec<String> = report
        .issues
        .iter()
        .filter(|i| i.rule == "T002")
        .map(|i| i.message.clone())
        .collect();
    assert_eq!(
        t002,
        ["status `pondering` is outside the recommended set"],
        "{:#?}",
        report.issues
    );
}

#[test]
fn verify_reports_skill_rules_with_their_paths() {
    let dir = tempdir().unwrap();
    write(
        dir.path(),
        "MANIFEST.md",
        "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Release tooling\n\n## When to Use\n\n- When cutting a release\n\n## Provisioning\n\n- skills: skills\n",
    );
    let skill = |name: &str, version: &str| {
        format!(
            "---\ntype: skill\ntitle: {name}\npermalink: {name}\ntags:\n- skills\nstatus: current\nrecorded_at: 2026-01-01\nname: {name}\ndescription: Does {name}.\nversion: {version}\n---\n\n# {name}\n\nWhat the skill does.\n"
        )
    };
    write(
        dir.path(),
        "agent-skills/release.md",
        &skill("release", "1.0"),
    );
    write(dir.path(), "assets/skills/ghost/run.sh", "echo ghost\n");
    write(dir.path(), "skills/hidden.md", &skill("hidden", "1.0.0"));

    let report = verify::verify_paths([dir.path()], &VerifyOptions::default()).unwrap();
    let mut k: Vec<_> = report
        .issues
        .iter()
        .filter(|i| i.rule.starts_with('K'))
        .map(|i| (i.rule, i.path.clone()))
        .collect();
    k.sort();
    assert_eq!(
        k,
        [
            ("K003", dir.path().join("agent-skills/release.md")),
            ("K004", dir.path().join("assets/skills/ghost")),
            ("K008", dir.path().join("skills/hidden.md")),
        ],
        "{:#?}",
        report.issues
    );
    assert_eq!(report.exit_code(), 1, "K008 is an error");
}

/// A skill's files linked from the domain root (`assets/skills/...`), as the
/// capture skill teaches, from an engram in a subfolder: the files are
/// there, so neither `L001` nor `L007` fires.
#[test]
fn a_root_relative_link_to_a_skill_file_from_a_subfolder_is_sound() {
    let body = "Run [check](assets/skills/n/run.sh) and read [guide](assets/skills/n/references/guide.md).";
    let found = rule_messages(
        &[
            "assets/skills/n/run.sh",
            "assets/skills/n/references/guide.md",
        ],
        "agent-skills/n.md",
        body,
    );
    assert!(found.is_empty(), "{found:?}");
}

/// A link from a subfolder is read from the root only in the spelling the
/// index counts as a reference to the file (`find_asset_refs`): one leading
/// `./`, a lowercase `assets/`, and the file's own letter case. Any other
/// spelling is resolved against the engram's folder, where it finds nothing.
#[test]
fn a_root_relative_link_counts_only_in_the_spelling_the_index_reads() {
    let sound = rule_messages(
        &["assets/skills/n/run.sh"],
        "agent-skills/n.md",
        "Run [a](./assets/skills/n/run.sh).",
    );
    assert!(sound.is_empty(), "{sound:?}");
    // A file on disk in `Assets/`, linked as `assets/...`: where the disk
    // folds case the index folds the folder and holds the file, so the link
    // is sound; where it tells case apart the index skips `Assets/`, so the
    // same link draws L007.
    let folded = rule_messages(
        &["Assets/skills/n/run.sh"],
        "agent-skills/n.md",
        "Run [a](assets/skills/n/run.sh).",
    );
    if disk_folds_case() {
        assert!(folded.is_empty(), "{folded:?}");
    } else {
        assert_eq!(folded.len(), 1, "{folded:?}");
        assert!(folded[0].starts_with("L007"), "{folded:?}");
        // With both folders on disk, the index reads only `assets/`: a file
        // that is only in `Assets/` draws L007, one in `assets/` is sound.
        let both = rule_messages(
            &["assets/skills/n/keep.sh", "Assets/skills/n/run.sh"],
            "agent-skills/n.md",
            "Run [a](assets/skills/n/run.sh) and [b](assets/skills/n/keep.sh).",
        );
        assert_eq!(both.len(), 1, "{both:?}");
        assert!(both[0].contains("assets/skills/n/run.sh"), "{both:?}");
    }
    // From a subfolder and from the root alike: from the root the folder
    // fallback would land on the same path, so it must not apply.
    for from in ["agent-skills/n.md", "pump.md"] {
        for link in [
            "././assets/skills/n/run.sh",
            "Assets/skills/n/run.sh",
            "assets/skills/n/Run.sh",
        ] {
            let found = rule_messages(
                &["assets/skills/n/run.sh"],
                from,
                &format!("Run [a]({link})."),
            );
            assert_eq!(found.len(), 1, "{from} {link}: {found:?}");
            assert!(found[0].starts_with("L007"), "{from} {link}: {found:?}");
        }
    }
}

/// A link that climbs into a folder named `assets` below the domain root
/// names an engram there, not an attachment: it is checked as a note link.
#[test]
fn a_climbing_link_into_a_nested_assets_folder_is_a_note_link() {
    let body = "See [x](../assets/x.md).";
    let found = rule_messages(&[], "notes/sub/a.md", body);
    assert_eq!(found, vec!["L001 Warning broken link to `../assets/x.md`"]);
}

/// A wikilink spelled as a file under `assets/` never resolves; its `L001`
/// says to link the file with a relative markdown link.
#[test]
fn a_wikilink_to_an_asset_path_names_the_markdown_link_form() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("plant");
    write(&root, "MANIFEST.md", CLEAN_MANIFEST);
    write(&root, "assets/skills/n/run.sh", "echo\n");
    write(
        &root,
        "agent-skills/n.md",
        "---\ntype: engram\ntitle: Pump\npermalink: pump\ntags:\n- plant\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Pump\n\nRun [[assets/skills/n/run.sh]] and see [[Nothing Here]].\n\nA second paragraph of prose, so the body clears the minimum line count.\n",
    );
    let report = verify::verify_paths([root.as_path()], &VerifyOptions::default()).unwrap();
    let l001: Vec<_> = report.issues.iter().filter(|i| i.rule == "L001").collect();
    assert_eq!(l001.len(), 2, "{l001:#?}");
    let on_asset = l001
        .iter()
        .find(|i| i.message.contains("assets/skills/n/run.sh"))
        .expect("the asset wikilink");
    assert_eq!(
        on_asset.fix.as_deref(),
        Some(
            "link a file with a relative markdown link, such as [assets/skills/n/run.sh](assets/skills/n/run.sh), never with a wikilink"
        )
    );
    let other = l001
        .iter()
        .find(|i| i.message.contains("Nothing Here"))
        .expect("the plain wikilink");
    assert_eq!(other.fix, None);
}

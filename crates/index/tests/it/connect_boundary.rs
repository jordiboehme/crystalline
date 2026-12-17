//! Every production Postgres connection is opened through
//! `postgres::session` (`connect_options`, `connect_one`) or a pool that
//! `PostgresStore::build_with` in `postgres/mod.rs` builds from those
//! options. That is what puts the RDS IAM token into every connect: a
//! connection opened from a URL anywhere else would sign in without it.
//!
//! The test scans the non-test code of every crate's `src` for the sqlx
//! calls that open a connection or parse a URL into connect options, and
//! allows them only in those two files. `mod.rs` also parses a URL in
//! `database_key`, which opens nothing. Test items (the item after a
//! `#[cfg(test)]`, or a file whose name ends in `tests.rs`) and comment
//! lines are not scanned.

use std::path::{Path, PathBuf};

use walkdir::WalkDir;

/// The calls that open a Postgres connection or build its options from a
/// URL.
const OPENERS: [&str; 6] = [
    "PgConnectOptions::from_str",
    "PgConnection::connect(",
    "PgPool::connect",
    "connect_with(",
    "connect_lazy(",
    "connect_lazy_with(",
];

/// The files allowed to use them.
const ALLOWED: [&str; 2] = [
    "crates/index/src/postgres/session.rs",
    "crates/index/src/postgres/mod.rs",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

/// Whether `line` is an attribute that compiles the next item only in
/// tests: `#[cfg(test)]`, or `test` inside `all(...)`.
fn is_test_cfg(line: &str) -> bool {
    let line = line.trim();
    line == "#[cfg(test)]" || line.starts_with("#[cfg(all(test,")
}

/// The code of `text` without its test items and comment lines. An item
/// after a test `cfg` is skipped whole: one line when it ends in `;` (a
/// `mod x;`), otherwise up to its matching closing brace.
fn production_code(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !is_test_cfg(lines[i]) {
            if !lines[i].trim_start().starts_with("//") {
                kept.push(lines[i]);
            }
            i += 1;
            continue;
        }
        // Past the attribute and any further attributes on the same item.
        i += 1;
        while i < lines.len() && lines[i].trim_start().starts_with("#[") {
            i += 1;
        }
        let mut depth = 0i64;
        let mut opened = false;
        while i < lines.len() {
            let line = lines[i];
            depth += line.matches('{').count() as i64 - line.matches('}').count() as i64;
            opened |= line.contains('{');
            i += 1;
            if (!opened && line.trim_end().ends_with(';')) || (opened && depth <= 0) {
                break;
            }
        }
    }
    kept.join("\n")
}

#[test]
fn test_items_are_skipped_and_the_code_after_them_is_scanned() {
    let text = "#[cfg(test)]\nmod lint;\nfn a() { x }\n#[cfg(test)]\nmod tests {\n    fn b() { y }\n}\nfn c() { z }\n";
    let code = production_code(text);
    assert!(code.contains("fn a()") && code.contains("fn c()"), "{code}");
    assert!(!code.contains("lint") && !code.contains("fn b()"), "{code}");
}

#[test]
fn postgres_connections_are_opened_only_through_the_session_module() {
    let root = workspace_root();
    let mut found = Vec::new();
    for entry in WalkDir::new(root.join("crates")) {
        let entry = entry.expect("walk crates");
        let path = entry.path();
        let rel = path
            .strip_prefix(&root)
            .expect("under the root")
            .to_string_lossy()
            .replace('\\', "/");
        let in_src = rel.split('/').nth(2) == Some("src");
        if !in_src || path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        // A test module kept in a file of its own (`tests.rs`,
        // `pg_iam_tests.rs`) is test code as a whole.
        if ALLOWED.contains(&rel.as_str()) || rel.ends_with("tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(path).expect("read a source file");
        let code = production_code(&text);
        for opener in OPENERS {
            if code.contains(opener) {
                found.push(format!("{rel}: {opener}"));
            }
        }
    }
    assert!(
        found.is_empty(),
        "open Postgres connections through postgres::session (connect_one, connect_options), not here:\n{}",
        found.join("\n")
    );
}

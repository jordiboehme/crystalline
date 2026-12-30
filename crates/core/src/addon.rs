//! The optional GPU add-on for Windows x64: which files it holds and what
//! each of them must hash to.
//!
//! The add-on is a zip of its own on the release page. `scripts/gpu-addon.sh`
//! builds it from pinned Microsoft packages, and `addon/pins.txt` is the one
//! table of its files: the script reads it at build time and this module
//! compiles it in, so the binary knows every file before it ever sees one.

use std::sync::LazyLock;

use crate::update::Sha256Digest;

/// The version of the add-on this build works with, the one `pins.txt`
/// names. It changes when a pinned package does, not with every release.
pub const ADDON_VERSION: &str = "ort1.32.0-webgpu0.6.0";

const PINS: &str = include_str!("addon/pins.txt");

/// One file of the add-on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedFile {
    /// The file's name in the add-on, which has no folders.
    pub name: &'static str,
    /// What its bytes must hash to.
    pub sha256: Sha256Digest,
    /// Its size.
    pub bytes: u64,
}

/// Every file of the add-on except its `manifest.json`: the three DLLs and
/// the licence texts.
pub fn pinned_files() -> &'static [PinnedFile] {
    static FILES: LazyLock<Vec<PinnedFile>> =
        LazyLock::new(|| parse_pins(PINS).expect("the compiled-in pin table parses"));
    &FILES
}

/// The release asset that holds the add-on, for a Crystalline version
/// without its `v`.
pub fn addon_asset_name(version: &str) -> String {
    format!("crystalline-gpu-v{version}-windows-amd64.zip")
}

/// Reads the table; the comment at its top explains the three kinds of line.
/// Anything it does not know is an error, so a typo fails the tests instead
/// of dropping a file.
fn parse_pins(text: &'static str) -> Result<Vec<PinnedFile>, String> {
    let mut version = None;
    let mut in_package = false;
    let mut files: Vec<PinnedFile> = Vec::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |why: &str| format!("{why}: {line}");
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            ["version", found] => {
                if version.replace(found).is_some() {
                    return Err(bad("a second version"));
                }
            }
            ["package", url, sha256] => {
                if !url.starts_with("https://") || Sha256Digest::from_hex(sha256).is_none() {
                    return Err(bad("not an https address and a sha256"));
                }
                in_package = true;
            }
            [sha256, bytes, name, _path] => {
                if !in_package {
                    return Err(bad("a file with no package above it"));
                }
                if !is_plain_name(name) {
                    return Err(bad("not a plain file name"));
                }
                // Windows folders ignore case.
                if files.iter().any(|f| f.name.eq_ignore_ascii_case(name)) {
                    return Err(bad("a name that is there already"));
                }
                files.push(PinnedFile {
                    name,
                    sha256: Sha256Digest::from_hex(sha256).ok_or_else(|| bad("not a sha256"))?,
                    bytes: bytes.parse().map_err(|_| bad("not a size"))?,
                });
            }
            _ => return Err(bad("not a line of the pin table")),
        }
    }
    if version != Some(ADDON_VERSION) {
        return Err(format!("the table is for {version:?}, not {ADDON_VERSION}"));
    }
    if files.is_empty() {
        return Err("the table names no file".to_string());
    }
    Ok(files)
}

/// Whether `name` is a file name with no folder in it.
fn is_plain_name(name: &str) -> bool {
    !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "00000000000000000000000000000000000000000000000000000000000000ff";

    /// Parses a table of `lines`, where `HEX` stands for a digest.
    fn parse(lines: &[&str]) -> Result<Vec<PinnedFile>, String> {
        let text = lines.join("\n").replace("HEX", HEX);
        parse_pins(Box::leak(text.into_boxed_str()))
    }

    #[test]
    fn a_pin_line_gives_its_name_digest_and_size() {
        let version = format!("version {ADDON_VERSION}");
        let files = parse(&[
            "# a comment",
            &version,
            "",
            "package https://example.com/a.zip HEX",
            "HEX  12  a.dll  lib/a.dll",
        ])
        .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "a.dll");
        assert_eq!(files[0].sha256.hex(), HEX);
        assert_eq!(files[0].bytes, 12);
    }

    #[test]
    fn a_pin_table_with_a_mistake_is_refused() {
        let version = format!("version {ADDON_VERSION}");
        let package = "package https://example.com/a.zip HEX";
        let file = "HEX  12  a.dll  lib/a.dll";
        let cases: [(&[&str], &str); 12] = [
            (&[package, file], "the table is for None"),
            (&["version other", package, file], "the table is for Some"),
            (&[&version, &version, package, file], "a second version"),
            (&[&version, file], "no package above it"),
            (&[&version, package], "names no file"),
            (
                &[&version, "package http://example.com HEX"],
                "not an https",
            ),
            (
                &[&version, "package https://example.com 12ab"],
                "not an https",
            ),
            (&[&version, package, "12ab 12 a.dll a.dll"], "not a sha256"),
            (&[&version, package, "HEX many a.dll a.dll"], "not a size"),
            (&[&version, package, "HEX 12 ../a.dll a.dll"], "not a plain"),
            (&[&version, package, file, "HEX 1 A.DLL a"], "there already"),
            (&[&version, package, "HEX 12 a.dll"], "not a line"),
        ];
        for (lines, why) in cases {
            let said = parse(lines).unwrap_err();
            assert!(said.contains(why), "{lines:?} gave {said}");
        }
    }
}

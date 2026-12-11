//! The provisioning receipt: a reconcile engine's (M5) memory of what it
//! last wrote into each harness's config directory, and the per-source
//! stamp it uses to tell "unchanged since the last scan" from "needs
//! rehashing" without reading every file on every run.
//!
//! One JSON file at `<state_dir>/provisions.json` holds every domain's
//! source stamps and every harness's installed state. The receipt is
//! disposable derived state in the same spirit as the search index: a
//! missing file means nothing has been provisioned yet, and a corrupt or
//! unknown-format file is an error the caller decides how to survive - a
//! reconcile run regenerates from empty, a read-only inspection skips
//! quietly.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config;
use crate::provision::model::is_plain_component;

/// The receipt format this crate writes. Bumped only on an incompatible
/// shape change; a reader errors on an unknown format rather than guessing
/// at its meaning.
const FORMAT: u32 = 1;

/// The whole receipt file: every domain's source stamps and every harness's
/// installed state, as of the last reconcile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvisionReceipt {
    /// Format marker, `FORMAT` today.
    pub format: u32,
    /// Domain name to its source stamps.
    #[serde(default)]
    pub sources: BTreeMap<String, DomainSources>,
    /// Harness id (the same spelling [`crate::harness::HarnessKind::id`]
    /// produces) to its installed state.
    #[serde(default)]
    pub harnesses: BTreeMap<String, HarnessState>,
    /// The skill engrams the last apply with a listing settled: domain name
    /// to each file's key (`skills/<name>/<path>`) and its lowercase hex
    /// sha256 as served. A skill is settled when its bytes came or every
    /// copy already holds them; one whose new bytes did not come is left
    /// out, so the session prefilter, which compares a fresh listing with
    /// this, wakes and asks for them. Not in `sources`: a skill engram has
    /// no file to stamp, and a virtual domain has no folder to walk.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub engram_skills: BTreeMap<String, BTreeMap<String, String>>,
    /// Which keys are skill engram copies: domain name to the keys of every
    /// skill engram file the last listing named, settled or not. A harness
    /// row whose key is listed under its own domain here is a skill
    /// engram's copy, which an apply without a daemon keeps as it is. Only
    /// an apply with a listing changes it, so a copy stays marked until a
    /// listing without it retires it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub engram_copies: BTreeMap<String, BTreeSet<String>>,
    /// The domains whose MANIFEST default (`provisioning: allow`) has
    /// installed something here and was named in a notice, so the notice
    /// comes once per domain. It also marks whose rows a session start has
    /// to take back when a MANIFEST stops allowing. Absent until a default
    /// applies, so a receipt without one keeps its bytes.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub default_told: BTreeSet<String>,
    /// The skills the last apply did not copy under their own name, because
    /// another domain ships the same one: domain name to the skill's name to
    /// the name of its copy, `null` for a skill left out
    /// ([`SkillNames`](crate::provision::clash::SkillNames)). A session start
    /// works the names out again and reconciles when they differ, which also
    /// covers a changed `domain_name` and a receipt from before 0.38.2, where
    /// no source file moved. Absent while no name clashes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skill_names: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

impl Default for ProvisionReceipt {
    fn default() -> ProvisionReceipt {
        ProvisionReceipt {
            format: FORMAT,
            sources: BTreeMap::new(),
            harnesses: BTreeMap::new(),
            engram_skills: BTreeMap::new(),
            engram_copies: BTreeMap::new(),
            default_told: BTreeSet::new(),
            skill_names: BTreeMap::new(),
        }
    }
}

impl ProvisionReceipt {
    /// Move everything the receipt records under domain `old` to `new`: the
    /// `sources` entry and every harness file and MCP whose origin domain is
    /// `old`. A harness record left on the old name would read as an orphan
    /// to the next reconcile, which removes what it installed. Answers whether
    /// anything moved; a second call answers `false`.
    ///
    /// Stamps already under `new` win over the old name's for the same key
    /// and the old name's other stamps join them. Which one is kept does not
    /// matter for correctness: a stamp is only a cache of the last scan, and a
    /// wrong one merely makes the next reconcile rehash that file.
    ///
    /// The decision fingerprint and the optional keys move too. When `new`
    /// already has a fingerprint it stays, else the old name's is taken; the
    /// two optional lists join. A wrong fingerprint only costs one extra
    /// reconcile, and a joined optional list can only hold back a newly
    /// optional notice, never raise a false one.
    pub fn rename_domain(&mut self, old: &str, new: &str) -> bool {
        if old == new {
            return false;
        }
        let mut moved = false;
        if let Some(sources) = self.sources.remove(old) {
            let target = self.sources.entry(new.to_string()).or_default();
            for (key, stamp) in sources.files {
                target.files.entry(key).or_insert(stamp);
            }
            if target.decision.is_none() {
                target.decision = sources.decision;
            }
            target.optional.extend(sources.optional);
            target.optional.sort();
            target.optional.dedup();
            moved = true;
        }
        if let Some(engrams) = self.engram_skills.remove(old) {
            let target = self.engram_skills.entry(new.to_string()).or_default();
            for (key, sha) in engrams {
                target.entry(key).or_insert(sha);
            }
            moved = true;
        }
        if let Some(keys) = self.engram_copies.remove(old) {
            self.engram_copies
                .entry(new.to_string())
                .or_default()
                .extend(keys);
            moved = true;
        }
        if let Some(names) = self.skill_names.remove(old) {
            let target = self.skill_names.entry(new.to_string()).or_default();
            for (skill, copy) in names {
                target.entry(skill).or_insert(copy);
            }
            moved = true;
        }
        if self.default_told.remove(old) {
            self.default_told.insert(new.to_string());
            moved = true;
        }
        for harness in self.harnesses.values_mut() {
            let files = harness.files.values_mut().map(|f| &mut f.domain);
            let mcps = harness.mcps.values_mut().map(|m| &mut m.domain);
            for domain in files.chain(mcps).filter(|d| *d == old) {
                *domain = new.to_string();
                moved = true;
            }
        }
        moved
    }
}

/// One domain's source stamps, keyed the same way a scan keys an
/// [`crate::provision::model::ArtifactFile`]: `"<kind.id()>/<rel>"`.
///
/// The stamps cover every scanned file of the domain, also the files its
/// decision leaves out: the session prefilter walks the source folders
/// without knowing the decision, so stamping only the selected files would
/// make it find more files than stamps and reconcile on every session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DomainSources {
    /// Key to stamp.
    #[serde(default)]
    pub files: BTreeMap<String, SourceStamp>,
    /// The domain's decision at the last apply, as
    /// [`crate::config::Provision::fingerprint`] writes it. `None` (and
    /// absent from the file) for plain `true`, so a receipt written before
    /// picks existed matches a plain `true` decision. The session prefilter
    /// compares it with the config's decision, so a hand-edited pick
    /// reconciles at the next session start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// The artifact keys (`<kind>/<name>`) the domain marked optional at the
    /// last apply, sorted. A key that is optional now but missing here was
    /// made optional since, which raises the newly optional notice once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<String>,
}

/// A cheap fingerprint of a source file as last scanned: its modification
/// time and size, cross-checked with its content hash so a reconcile engine
/// can skip rehashing a file whose mtime and size have not moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStamp {
    /// Modification time, Unix seconds.
    pub mtime: i64,
    /// File size in bytes.
    pub size: u64,
    /// Lowercase hex sha256 of the file's bytes as last scanned.
    pub sha256: String,
}

/// One harness's installed state: every file and MCP a reconcile run wrote
/// for it, and which domain each came from.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HarnessState {
    /// Desired-set key to installed file.
    #[serde(default)]
    pub files: BTreeMap<String, InstalledFile>,
    /// MCP name to installed MCP.
    #[serde(default)]
    pub mcps: BTreeMap<String, InstalledMcp>,
    /// Whether the last apply left this harness's skills out because it reads
    /// skills over MCP. The session prefilter compares it with this session's
    /// delivery, so a change runs a reconcile even when no source moved.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skills_over_mcp: bool,
}

/// One installed file's origin domain and content hash as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledFile {
    /// The domain that provisioned this file.
    pub domain: String,
    /// Lowercase hex sha256 of the file's bytes as written.
    pub sha256: String,
    /// The source this file was copied from, when the copy carries another
    /// name than the source ([`ProvisionReceipt::skill_names`]). Absent
    /// means the source has this row's own key and digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceFile>,
}

/// The source of a copy installed under another name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFile {
    /// The source's own key, `skills/<name>/<path>`.
    pub key: String,
    /// Lowercase hex sha256 of the source's bytes. A `SKILL.md` is written
    /// with its new name, so its copy has another digest.
    pub sha256: String,
}

impl InstalledFile {
    /// The key of the source this row was copied from, where `key` is the
    /// row's own key.
    pub fn source_key<'a>(&'a self, key: &'a str) -> &'a str {
        self.source.as_ref().map_or(key, |s| s.key.as_str())
    }

    /// The digest of the source this row was copied from.
    pub fn source_sha256(&self) -> &str {
        self.source
            .as_ref()
            .map_or(self.sha256.as_str(), |s| s.sha256.as_str())
    }
}

/// One installed MCP's origin domain and content hash as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledMcp {
    /// The domain that provisioned this MCP.
    pub domain: String,
    /// Lowercase hex sha256 of the MCP's `server` object as written.
    pub sha256: String,
}

/// The receipt's fixed location, `<state_dir>/provisions.json`.
pub fn receipt_path() -> anyhow::Result<PathBuf> {
    Ok(config::state_dir()?.join("provisions.json"))
}

/// Load the receipt. A missing file is the empty receipt (nothing
/// provisioned yet); an unreadable, unparseable or unknown-format file is an
/// error.
pub fn load(path: &Path) -> anyhow::Result<ProvisionReceipt> {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProvisionReceipt::default());
        }
        Err(e) => return Err(anyhow::anyhow!("could not read {}: {e}", path.display())),
        Ok(bytes) => bytes,
    };
    let receipt: ProvisionReceipt = serde_json::from_slice(&bytes).map_err(|e| {
        anyhow::anyhow!(
            "{} is not a valid provisioning receipt: {e}",
            path.display()
        )
    })?;
    if receipt.format != FORMAT {
        return Err(anyhow::anyhow!(
            "{} carries unknown receipt format {}",
            path.display(),
            receipt.format
        ));
    }
    Ok(receipt)
}

/// Write the receipt atomically, pretty-printed with a trailing newline,
/// matching how the cli's install receipt is written.
pub fn save(path: &Path, receipt: &ProvisionReceipt) -> anyhow::Result<()> {
    let mut text = serde_json::to_string_pretty(receipt)?;
    text.push('\n');
    config::save_bytes(path, text.as_bytes())?;
    Ok(())
}

/// Lowercase hex sha256 of raw bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut s = String::with_capacity(digest.len() * 2);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Whether a `files` key read back from the receipt is safe to split and
/// join onto a real directory. The receipt is plain JSON under
/// `<state_dir>/provisions.json`, editable by anything that can write there,
/// so every key it hands back is hostile until proven otherwise: a caller
/// must run this check before joining any component of `key` onto a path,
/// the same discipline [`crate::provision::model::is_plain_component`]
/// documents for a freshly scanned artifact. A key is plain when it is
/// non-empty and every `/`-separated component passes
/// [`crate::provision::model::is_plain_component`].
pub fn plain_rel_key(key: &str) -> bool {
    !key.is_empty() && key.split('/').all(is_plain_component)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_loads_as_the_empty_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let receipt = load(&dir.path().join("missing.json")).unwrap();
        assert_eq!(receipt.format, 1);
        assert!(receipt.sources.is_empty());
        assert!(receipt.harnesses.is_empty());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provisions.json");
        let mut receipt = ProvisionReceipt::default();
        receipt.sources.insert(
            "harbor".to_string(),
            DomainSources {
                files: BTreeMap::from([(
                    "skills/tide-tables/SKILL.md".to_string(),
                    SourceStamp {
                        mtime: 1_700_000_000,
                        size: 42,
                        sha256: sha256_hex(b"tide tables"),
                    },
                )]),
                decision: Some("except=skills/storm-warnings".to_string()),
                optional: vec!["mcps/lighthouse".to_string()],
            },
        );
        receipt.harnesses.insert(
            "claude-code".to_string(),
            HarnessState {
                files: BTreeMap::from([(
                    "skills/tide-tables/SKILL.md".to_string(),
                    InstalledFile {
                        domain: "harbor".to_string(),
                        sha256: sha256_hex(b"tide tables"),
                        source: None,
                    },
                )]),
                mcps: BTreeMap::from([(
                    "lighthouse".to_string(),
                    InstalledMcp {
                        domain: "harbor".to_string(),
                        sha256: sha256_hex(b"lighthouse server"),
                    },
                )]),
                skills_over_mcp: false,
            },
        );

        save(&path, &receipt).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.format, 1);
        let domain_sources = loaded.sources.get("harbor").unwrap();
        let stamp = domain_sources
            .files
            .get("skills/tide-tables/SKILL.md")
            .unwrap();
        assert_eq!(stamp.mtime, 1_700_000_000);
        assert_eq!(stamp.size, 42);
        assert_eq!(
            domain_sources.decision.as_deref(),
            Some("except=skills/storm-warnings")
        );
        assert_eq!(domain_sources.optional, vec!["mcps/lighthouse"]);
        let harness = loaded.harnesses.get("claude-code").unwrap();
        assert_eq!(
            harness.files["skills/tide-tables/SKILL.md"].domain,
            "harbor"
        );
        assert_eq!(harness.mcps["lighthouse"].domain, "harbor");

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'));
        assert!(text.contains("\n  "));
    }

    fn stamp(text: &[u8]) -> SourceStamp {
        SourceStamp {
            mtime: 1_700_000_000,
            size: text.len() as u64,
            sha256: sha256_hex(text),
        }
    }

    /// A receipt with sources under `eng` and `ops`, and one harness holding a
    /// file and an MCP from each.
    fn two_domain_receipt() -> ProvisionReceipt {
        let mut receipt = ProvisionReceipt::default();
        for domain in ["eng", "ops"] {
            receipt.sources.insert(
                domain.to_string(),
                DomainSources {
                    files: BTreeMap::from([(format!("skills/{domain}/SKILL.md"), stamp(b"x"))]),
                    decision: Some(format!("except=skills/{domain}-old")),
                    optional: vec![format!("skills/{domain}-extra")],
                },
            );
        }
        let file = |domain: &str| InstalledFile {
            domain: domain.to_string(),
            sha256: sha256_hex(b"x"),
            source: None,
        };
        let mcp = |domain: &str| InstalledMcp {
            domain: domain.to_string(),
            sha256: sha256_hex(b"server"),
        };
        receipt.harnesses.insert(
            "claude-code".to_string(),
            HarnessState {
                files: BTreeMap::from([
                    ("skills/eng/SKILL.md".to_string(), file("eng")),
                    ("skills/ops/SKILL.md".to_string(), file("ops")),
                ]),
                mcps: BTreeMap::from([
                    ("eng-mcp".to_string(), mcp("eng")),
                    ("ops-mcp".to_string(), mcp("ops")),
                ]),
                skills_over_mcp: false,
            },
        );
        receipt
    }

    #[test]
    fn renaming_a_domain_moves_its_sources_and_every_harness_record() {
        let mut receipt = two_domain_receipt();
        assert!(receipt.rename_domain("eng", "platform"));

        assert!(!receipt.sources.contains_key("eng"));
        assert!(
            receipt.sources["platform"]
                .files
                .contains_key("skills/eng/SKILL.md")
        );
        assert_eq!(
            receipt.sources["platform"].decision.as_deref(),
            Some("except=skills/eng-old"),
            "the decision fingerprint moves with the stamps"
        );
        assert_eq!(
            receipt.sources["platform"].optional,
            vec!["skills/eng-extra"]
        );
        assert!(receipt.sources.contains_key("ops"));
        let harness = &receipt.harnesses["claude-code"];
        assert_eq!(harness.files["skills/eng/SKILL.md"].domain, "platform");
        assert_eq!(harness.mcps["eng-mcp"].domain, "platform");
        assert_eq!(harness.files["skills/ops/SKILL.md"].domain, "ops");
        assert_eq!(harness.mcps["ops-mcp"].domain, "ops");

        receipt.default_told.insert("told".to_string());
        assert!(receipt.rename_domain("told", "told-too"));
        assert!(receipt.default_told.contains("told-too"));
        assert!(!receipt.default_told.contains("told"));

        assert!(
            !receipt.rename_domain("eng", "platform"),
            "a second call finds nothing under the old name"
        );
        assert!(!receipt.rename_domain("never", "seen"));
        assert!(!receipt.rename_domain("ops", "ops"));
    }

    /// Stamps already under the new name win over the old name's for the same
    /// key, since they are the later scan; the old name's other stamps join
    /// them.
    #[test]
    fn renaming_onto_existing_sources_keeps_the_new_names_stamps() {
        let mut receipt = two_domain_receipt();
        receipt.sources.insert(
            "platform".to_string(),
            DomainSources {
                files: BTreeMap::from([("skills/eng/SKILL.md".to_string(), stamp(b"newer"))]),
                decision: None,
                optional: vec!["mcps/platform-only".to_string()],
            },
        );
        receipt
            .sources
            .get_mut("eng")
            .unwrap()
            .files
            .insert("agents/extra.md".to_string(), stamp(b"extra"));
        assert!(receipt.rename_domain("eng", "platform"));
        assert!(!receipt.sources.contains_key("eng"));
        let files = &receipt.sources["platform"].files;
        assert_eq!(files["skills/eng/SKILL.md"], stamp(b"newer"));
        assert_eq!(files["agents/extra.md"], stamp(b"extra"));
        // The new name had no fingerprint, so the old name's is taken; the
        // optional lists join.
        assert_eq!(
            receipt.sources["platform"].decision.as_deref(),
            Some("except=skills/eng-old")
        );
        assert_eq!(
            receipt.sources["platform"].optional,
            vec!["mcps/platform-only", "skills/eng-extra"]
        );
    }

    #[test]
    fn renaming_onto_a_name_with_its_own_fingerprint_keeps_it() {
        let mut receipt = two_domain_receipt();
        assert!(receipt.rename_domain("eng", "ops"));
        assert_eq!(
            receipt.sources["ops"].decision.as_deref(),
            Some("except=skills/ops-old")
        );
        assert_eq!(
            receipt.sources["ops"].optional,
            vec!["skills/eng-extra", "skills/ops-extra"]
        );
    }

    /// A skill engram copy is told apart by its domain, so the record of the
    /// copied skill engrams moves with a rename too. Otherwise an apply
    /// without a daemon would no longer know the renamed domain's copies
    /// and retire them.
    #[test]
    fn renaming_moves_the_copied_skill_engrams() {
        let mut receipt = ProvisionReceipt::default();
        receipt.engram_skills.insert(
            "eng".to_string(),
            BTreeMap::from([("skills/checks/SKILL.md".to_string(), "aa".to_string())]),
        );
        receipt.engram_copies.insert(
            "eng".to_string(),
            BTreeSet::from(["skills/checks/SKILL.md".to_string()]),
        );
        assert!(receipt.rename_domain("eng", "platform"));
        assert!(!receipt.engram_copies.contains_key("eng"));
        assert!(receipt.engram_copies["platform"].contains("skills/checks/SKILL.md"));
        assert!(!receipt.engram_skills.contains_key("eng"));
        assert_eq!(
            receipt.engram_skills["platform"]["skills/checks/SKILL.md"],
            "aa"
        );
    }

    /// The names the clash gave go with the domain, the skills left out too.
    #[test]
    fn renaming_moves_the_names_of_the_copied_skills() {
        let mut receipt = ProvisionReceipt::default();
        let names = BTreeMap::from([
            ("checks".to_string(), Some("eng-checks".to_string())),
            ("left-out".to_string(), None),
        ]);
        receipt.skill_names.insert("eng".to_string(), names.clone());
        assert!(receipt.rename_domain("eng", "platform"));
        assert_eq!(
            receipt.skill_names,
            BTreeMap::from([("platform".to_string(), names)])
        );
    }

    /// Without a clash the receipt looks as 0.38.1 wrote it, and with one the
    /// new fields survive a round trip.
    #[test]
    fn a_receipt_from_0_38_1_loads_and_the_clash_fields_are_written_only_when_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provisions.json");
        std::fs::write(
            &path,
            r#"{"format": 1, "sources": {}, "harnesses": {"codex": {"files":
                {"skills/x/SKILL.md": {"domain": "eng", "sha256": "aa"}}, "mcps": {}}}}"#,
        )
        .unwrap();
        let mut receipt = load(&path).unwrap();
        assert!(receipt.skill_names.is_empty());
        save(&path, &receipt).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("skill_names"), "{text}");
        assert!(!text.contains("source\""), "{text}");

        let row = receipt
            .harnesses
            .get_mut("codex")
            .unwrap()
            .files
            .get_mut("skills/x/SKILL.md")
            .unwrap();
        assert_eq!(row.source_key("skills/x/SKILL.md"), "skills/x/SKILL.md");
        assert_eq!(row.source_sha256(), "aa");
        let source = SourceFile {
            key: "skills/y/SKILL.md".to_string(),
            sha256: "bb".to_string(),
        };
        row.source = Some(source.clone());
        receipt.skill_names.insert(
            "eng".to_string(),
            BTreeMap::from([
                ("y".to_string(), Some("x".to_string())),
                ("z".to_string(), None),
            ]),
        );
        save(&path, &receipt).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.skill_names, receipt.skill_names);
        let row = &loaded.harnesses["codex"].files["skills/x/SKILL.md"];
        assert_eq!(row.source, Some(source));
        assert_eq!(row.source_key("skills/x/SKILL.md"), "skills/y/SKILL.md");
        assert_eq!(row.source_sha256(), "bb");
    }

    #[test]
    fn a_receipt_without_decision_or_optional_loads_and_writes_neither() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provisions.json");
        std::fs::write(
            &path,
            r#"{"format": 1, "sources": {"harbor": {"files": {}}}, "harnesses": {}}"#,
        )
        .unwrap();
        let receipt = load(&path).unwrap();
        assert_eq!(receipt.sources["harbor"].decision, None);
        assert!(receipt.sources["harbor"].optional.is_empty());
        save(&path, &receipt).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("decision"), "{text}");
        assert!(!text.contains("optional"), "{text}");
    }

    #[test]
    fn corrupt_json_and_unknown_format_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, "{ nope").unwrap();
        assert!(load(&corrupt).is_err(), "corrupt JSON is an error");

        let future = dir.path().join("future.json");
        std::fs::write(
            &future,
            r#"{ "format": 99, "sources": {}, "harnesses": {} }"#,
        )
        .unwrap();
        assert!(load(&future).is_err(), "an unknown format is an error");
    }

    #[test]
    fn sha256_hex_is_the_lowercase_hex_digest() {
        // Known vector: sha256 of the empty input.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn plain_rel_key_accepts_ordinary_keys() {
        assert!(plain_rel_key("skills/tide-tables/SKILL.md"));
        assert!(plain_rel_key("agents/quartermaster.md"));
        assert!(plain_rel_key("lighthouse"));
    }

    #[test]
    fn plain_rel_key_rejects_hostile_rows() {
        assert!(!plain_rel_key("../x"));
        assert!(!plain_rel_key("a:b"));
        assert!(!plain_rel_key("a/../b"));
        assert!(!plain_rel_key("/absolute"));
        assert!(!plain_rel_key(""));
        assert!(!plain_rel_key("a//b"));
        assert!(!plain_rel_key("skills/.hidden/SKILL.md"));
    }
}

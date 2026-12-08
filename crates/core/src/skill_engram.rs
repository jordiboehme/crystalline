//! Skill engrams: an engram of `type: skill` whose files live under
//! `assets/skills/<name>/`, served over MCP as a skill next to the folder
//! skills a MANIFEST declares.
//!
//! This module holds the rules a skill engram is read and served by, and
//! nothing that needs a store: which keys it carries ([`SkillEngram`]), what
//! keeps it from being served ([`SkillEngram::findings`],
//! [`is_served_status`]), the `SKILL.md` it is served as
//! ([`SkillEngram::skill_md`], the same bytes for the same engram in every
//! release), how its links read once the body is served from the skill's own
//! folder ([`rewrite_links_to_skill`]) and the two rewrites a rename and an
//! adoption need ([`rewrite_skill_folder_links`],
//! [`rewrite_links_to_assets`]). The engine reads the files and the link
//! addresses from the index and hands them in.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use indexmap::IndexMap;
use serde_yaml_ng::{Mapping, Value};

use crate::YamlValue;
use crate::address::{SCHEME, path_permalink};
use crate::attachment::{canonical_asset_path, is_under_assets};
use crate::index::escape_link_url;
use crate::linked::reference_definition;
use crate::parse::{FenceTracker, parse_engram};
use crate::reflection::links::{code_spans, decode_target, read_destination};
use crate::served_skill::{
    ServedSkill, SkillFile, SkillOrigin, is_valid_skill_name, skill_prefix_for_domain,
};
use crate::time::Day;

/// The `type` a skill engram carries.
pub const SKILL_TYPE: &str = "skill";
/// The folder skill engrams are written to unless a caller names another.
pub const DEFAULT_SKILL_ENGRAM_FOLDER: &str = "agent-skills/";
/// The folder under which every skill engram keeps its files, one folder per
/// skill name.
pub const SKILLS_ASSET_ROOT: &str = "assets/skills/";
/// The version a new skill engram starts at.
pub const FIRST_SKILL_VERSION: &str = "1.0.0";
/// The most characters a skill `description` may have.
pub const SKILL_DESCRIPTION_LIMIT: usize = 1024;
/// The most characters a skill `compatibility` may have.
pub const SKILL_COMPATIBILITY_LIMIT: usize = 500;

/// The file every served skill opens with.
const SKILL_MD: &str = "SKILL.md";
/// The statuses that keep a skill engram from being served, compared
/// trimmed and ASCII lowercased.
const UNSERVED_STATUSES: [&str; 4] = ["draft", "archived", "superseded", "retired"];

/// The folder that holds the files of the skill `name`:
/// `assets/skills/<name>/`.
pub fn skill_asset_dir(name: &str) -> String {
    format!("{SKILLS_ASSET_ROOT}{name}/")
}

/// The part of the domain-relative path `rel` below `assets/skills/`, with
/// the `assets` and `skills` segments matched in any letter case: one
/// folder on a case-insensitive disk, and one path to verify's `E009`.
fn below_skills_root(rel: &str) -> Option<&str> {
    let (first, rest) = rel.split_once('/')?;
    if !is_under_assets(first) {
        return None;
    }
    let (skills, below) = rest.split_once('/')?;
    skills.eq_ignore_ascii_case("skills").then_some(below)
}

/// Whether the domain-relative path `rel` names a file inside a folder
/// under `assets/skills/`, whatever the folder's name: such a file is a
/// skill's file, never an engram, even in a folder no skill could be named
/// after (verify's `K004` reports that folder).
pub fn is_in_skill_folder(rel: &str) -> bool {
    below_skills_root(rel)
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(folder, below)| !folder.is_empty() && !below.is_empty())
}

/// Whether the domain-relative path `rel` lies under `assets/skills/`. The
/// `assets` and `skills` segments are matched in any case, as
/// [`skill_file_of_asset`] matches them.
pub fn is_skill_path(rel: &str) -> bool {
    below_skills_root(rel).is_some_and(|rest| !rest.is_empty())
}

/// The skill an asset path belongs to and the path inside its folder:
/// `assets/skills/x/scripts/a.sh` gives `x` and `scripts/a.sh`. The
/// `assets` and `skills` segments and the name are matched in any letter
/// case, so the name comes back folded to lowercase; it is given only when
/// [`is_valid_skill_name`] accepts it, since no skill can own a folder of
/// another name. `None` for a path outside `assets/skills/` and for one
/// that names no file below a skill folder (`assets/skills/x`,
/// `assets/skills/guide.md`).
pub fn skill_file_of_asset(rel: &str) -> Option<(String, &str)> {
    let (name, below) = below_skills_root(rel)?.split_once('/')?;
    let name = name.to_ascii_lowercase();
    (is_valid_skill_name(&name) && !below.is_empty()).then_some((name, below))
}

/// The folder of the skill `name` that the asset paths `paths` hold files
/// in, spelled as the paths spell it (`assets/Skills/Foo/`). On a disk that
/// tells letter case apart, `foo/` and `Foo/` are two folders that both read
/// as the skill `foo` ([`skill_file_of_asset`]). One spelling is the skill's;
/// of several, the exact one ([`skill_asset_dir`]) is. Several spellings and
/// none of them exact is a clash: they are all named, sorted, and no folder
/// is the skill's.
pub fn skill_folder_spelling<'a>(
    name: &str,
    paths: impl IntoIterator<Item = &'a str>,
) -> SkillFolder {
    let mut spellings: Vec<String> = Vec::new();
    for path in paths {
        let Some((owner, below)) = skill_file_of_asset(path) else {
            continue;
        };
        if !owner.eq_ignore_ascii_case(name) {
            continue;
        }
        let folder = &path[..path.len() - below.len()];
        if !spellings.iter().any(|seen| seen == folder) {
            spellings.push(folder.to_string());
        }
    }
    spellings.sort();
    let exact = skill_asset_dir(name);
    match spellings.len() {
        0 => SkillFolder::Empty,
        1 => SkillFolder::One(spellings.remove(0)),
        _ if spellings.contains(&exact) => SkillFolder::One(exact),
        _ => SkillFolder::Clash(spellings),
    }
}

/// What [`skill_folder_spelling`] finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillFolder {
    /// No file of the skill.
    Empty,
    /// The folder the skill's files are in, with its trailing `/`.
    One(String),
    /// Folders that differ only in letter case, none of them exact.
    Clash(Vec<String>),
}

impl SkillFolder {
    /// Whether `path` lies in the folder this names; `false` for a clash.
    pub fn holds(&self, path: &str) -> bool {
        matches!(self, SkillFolder::One(folder) if path.starts_with(folder.as_str()))
    }

    /// Whether the file `path` counts toward the skill limits: it lies in
    /// the skill's folder, or, in a clash, in any spelling of it (none is
    /// the skill's, so all of them count). Serving, the upload limit, a
    /// rename and verify's `K005` all count by this one rule.
    pub fn counts(&self, path: &str) -> bool {
        match self {
            SkillFolder::Empty => false,
            SkillFolder::One(_) => self.holds(path),
            SkillFolder::Clash(_) => true,
        }
    }

    /// The folder this names, when there is one.
    pub fn folder(&self) -> Option<&str> {
        match self {
            SkillFolder::One(folder) => Some(folder),
            _ => None,
        }
    }

    /// The sentence for a clash: the folders, each in backticks.
    pub fn clash_text(&self) -> Option<String> {
        match self {
            SkillFolder::Clash(folders) => Some(
                folders
                    .iter()
                    .map(|f| format!("`{f}`"))
                    .collect::<Vec<_>>()
                    .join(" and "),
            ),
            _ => None,
        }
    }
}

/// The skill name an asset path belongs to, as [`skill_file_of_asset`]
/// reads it: `assets/skills/x/a.sh` gives `x`.
pub fn skill_name_of_asset(rel: &str) -> Option<String> {
    skill_file_of_asset(rel).map(|(name, _)| name)
}

/// Whether a skill engram with `status` and `valid_to` is served on
/// `today`: not when its status is `draft`, `archived`, `superseded` or
/// `retired` (trimmed, ASCII case folded), and not when `valid_to` lies
/// before today. A `valid_to` of today is still served.
pub fn is_served_status(status: &str, valid_to: Option<Day>, today: Day) -> bool {
    let status = status.trim().to_ascii_lowercase();
    !UNSERVED_STATUSES.contains(&status.as_str()) && valid_to.is_none_or(|end| end >= today)
}

/// A skill version: `MAJOR.MINOR.PATCH`, three non-negative integers with no
/// prefix and no suffix. Ordered by number, so `1.10.0` is above `1.9.9`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SkillVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SkillVersion {
    /// The version `s` names, or `None` when it is not exactly three
    /// dot-separated runs of ASCII digits, each without a leading zero
    /// unless it is `0` (as SemVer reads it).
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.split('.');
        let mut number = || -> Option<u64> {
            let part = parts.next()?;
            // SemVer: no leading zero, other than `0` itself.
            if part.is_empty()
                || !part.bytes().all(|b| b.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
            {
                return None;
            }
            part.parse().ok()
        };
        let version = SkillVersion {
            major: number()?,
            minor: number()?,
            patch: number()?,
        };
        parts.next().is_none().then_some(version)
    }

    /// `MAJOR.MINOR.PATCH`.
    pub fn render(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// One skill engram as its frontmatter and body give it. The served keys
/// are kept as written; [`SkillEngram::findings`] says which of them keep it
/// from being served.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillEngram {
    /// Frontmatter `name`, the skill's name and its folder under
    /// `assets/skills/`.
    pub name: Option<String>,
    pub description: Option<String>,
    /// Frontmatter `version` as text, also when YAML read it as a number.
    pub version: Option<String>,
    /// Frontmatter `status`, empty when absent.
    pub status: String,
    pub valid_to: Option<Day>,
    pub license: Option<YamlValue>,
    pub compatibility: Option<YamlValue>,
    /// Frontmatter `allowed-tools`.
    pub allowed_tools: Option<YamlValue>,
    /// Frontmatter `metadata` in its written order, empty when absent or not
    /// a mapping.
    pub metadata: IndexMap<String, YamlValue>,
    /// Frontmatter `metadata` as written, so a value that is no mapping is
    /// still a finding.
    metadata_written: Option<YamlValue>,
    /// The body as written, frontmatter excluded.
    pub body: String,
    /// The domain-relative path of the engram file.
    pub path: String,
    /// Frontmatter `permalink`, else the one the path gives.
    pub permalink: String,
    /// Frontmatter `generated.by`: who wrote this revision, `None` when the
    /// engram carries no provenance.
    pub author: Option<String>,
}

/// One key problem that keeps a skill engram from being served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFinding {
    /// `K001` a missing key, `K002` a malformed name, description or
    /// optional Agent Skills key, `K003` a malformed version.
    pub code: &'static str,
    /// The frontmatter key the finding is about.
    pub key: &'static str,
    pub message: String,
}

impl SkillFinding {
    fn new(code: &'static str, key: &'static str, message: String) -> Self {
        SkillFinding { code, key, message }
    }
}

/// Engram link targets mapped to their `crystalline://` address. A wikilink
/// is keyed by its target as written; a relative `.md` link by its
/// domain-relative path, so `../notes/howto.md` from `agent-skills/` is
/// keyed as `notes/howto.md`. The engine fills it from the index; a target
/// missing here is served as written.
pub type LinkAddresses = BTreeMap<String, String>;

/// The text of a scalar frontmatter value: a string as it is, a number or a
/// boolean as YAML writes it (`1.0` stays `1.0`). `None` for anything else.
fn scalar_text(value: &YamlValue) -> Option<String> {
    match value {
        YamlValue::String(s) => Some(s.clone()),
        YamlValue::Int(_) | YamlValue::Float(_) | YamlValue::Bool(_) => {
            serde_yaml_ng::to_string(&value.to_backend())
                .ok()
                .map(|s| s.trim_end().to_string())
        }
        _ => None,
    }
}

/// The text of the top-level frontmatter key `key` of `source` as it is
/// written, without a trailing comment: `version: 1.10 # x` gives `1.10`.
/// `None` when the key is not on one line of its own at the top level.
fn written_scalar(source: &str, key: &str) -> Option<String> {
    let parts = crate::frontmatter::split_frontmatter(source)?;
    parts.yaml.lines().find_map(|line| {
        let rest = line.strip_prefix(key)?.strip_prefix(':')?;
        let rest = rest.split(" #").next().unwrap_or(rest).trim();
        (!rest.is_empty()).then(|| rest.to_string())
    })
}

/// Whether a frontmatter text is absent or blank.
fn blank(value: Option<&str>) -> bool {
    value.is_none_or(|s| s.trim().is_empty())
}

/// `K002` findings for the optional Agent Skills keys of a skill, in the
/// order they are served: `license` must be non-empty text,
/// `compatibility` text of 1 to [`SKILL_COMPATIBILITY_LIMIT`] characters,
/// `allowed-tools` one text of tool names separated by spaces (not a list),
/// and `metadata` a mapping whose values are all text (the first key that
/// is not is named). A key that is absent is fine. A `metadata.version` is
/// left out: the skill's own `version` takes its place when served. YAML
/// keys are always read as text.
pub fn optional_key_findings(
    license: Option<&YamlValue>,
    compatibility: Option<&YamlValue>,
    allowed_tools: Option<&YamlValue>,
    metadata: Option<&YamlValue>,
) -> Vec<SkillFinding> {
    let mut findings = Vec::new();
    if let Some(license) = license
        && license.as_str().is_none_or(|s| s.trim().is_empty())
    {
        findings.push(SkillFinding::new(
            "K002",
            "license",
            "the skill `license` must be text that is not empty, such as MIT".to_string(),
        ));
    }
    if let Some(compatibility) = compatibility {
        match compatibility.as_str() {
            Some(text) if !text.trim().is_empty() => {
                let count = text.chars().count();
                if count > SKILL_COMPATIBILITY_LIMIT {
                    findings.push(SkillFinding::new(
                        "K002",
                        "compatibility",
                        format!(
                            "the skill `compatibility` has {count} characters, more than the {SKILL_COMPATIBILITY_LIMIT} a skill may carry"
                        ),
                    ));
                }
            }
            _ => findings.push(SkillFinding::new(
                "K002",
                "compatibility",
                format!(
                    "the skill `compatibility` must be text of 1 to {SKILL_COMPATIBILITY_LIMIT} characters"
                ),
            )),
        }
    }
    if let Some(tools) = allowed_tools
        && tools.as_str().is_none()
    {
        findings.push(SkillFinding::new(
            "K002",
            "allowed-tools",
            "the skill `allowed-tools` must be one text of tool names separated by spaces, such as `Bash Read`, not a list".to_string(),
        ));
    }
    match metadata {
        None => {}
        Some(YamlValue::Mapping(map)) => {
            if let Some(key) = map
                .iter()
                .find(|(k, v)| k.as_str() != "version" && v.as_str().is_none())
                .map(|(k, _)| k)
            {
                findings.push(SkillFinding::new(
                    "K002",
                    "metadata",
                    format!(
                        "the skill `metadata` key `{key}` must have a text value; put a number or a date in quotes"
                    ),
                ));
            }
        }
        Some(_) => findings.push(SkillFinding::new(
            "K002",
            "metadata",
            "the skill `metadata` must be a mapping of text keys to text values".to_string(),
        )),
    }
    findings
}

impl SkillEngram {
    /// The skill engram `source` holds at the domain-relative `path`. `None`
    /// when the source does not parse or its type is not `skill`.
    pub fn from_source(path: &str, source: &str) -> Option<SkillEngram> {
        let engram = parse_engram(source).ok()?;
        let front = engram.frontmatter;
        if front.engram_type.trim() != SKILL_TYPE {
            return None;
        }
        let text = |key: &str| front.extra.get(key).and_then(scalar_text);
        let value = |key: &str| front.extra.get(key).cloned();
        // A version YAML read as a number keeps the text it was written as:
        // `1.10` is a float to YAML, which would print it as `1.1`.
        let version = match front.extra.get("version") {
            Some(YamlValue::Int(_) | YamlValue::Float(_)) => {
                written_scalar(source, "version").or_else(|| text("version"))
            }
            _ => text("version"),
        };
        Some(SkillEngram {
            name: text("name"),
            version,
            license: value("license"),
            compatibility: value("compatibility"),
            allowed_tools: value("allowed-tools"),
            metadata: front
                .extra
                .get("metadata")
                .and_then(YamlValue::as_mapping)
                .cloned()
                .unwrap_or_default(),
            metadata_written: value("metadata"),
            description: front.description,
            status: front.status.unwrap_or_default(),
            valid_to: front.valid_to,
            permalink: front.permalink.unwrap_or_else(|| path_permalink(path)),
            author: front.generated.map(|generated| generated.by),
            body: engram.body,
            path: path.to_string(),
        })
    }

    /// The key problems that keep this engram from being served, in the
    /// order `name`, `description`, `version`, then the optional Agent
    /// Skills keys: `K001` for a missing key, `K002` for a name
    /// [`is_valid_skill_name`] refuses, a description over
    /// [`SKILL_DESCRIPTION_LIMIT`] characters or an optional key of the
    /// wrong shape ([`optional_key_findings`]), `K003` for a version
    /// [`SkillVersion::parse`] refuses.
    pub fn findings(&self) -> Vec<SkillFinding> {
        let mut findings = Vec::new();
        match self.name.as_deref() {
            name if blank(name) => findings.push(SkillFinding::new(
                "K001",
                "name",
                "a skill engram needs a `name`: lowercase letters, digits and single hyphens, at most 64 characters".to_string(),
            )),
            Some(name) if !is_valid_skill_name(name) => findings.push(SkillFinding::new(
                "K002",
                "name",
                format!(
                    "skill name `{name}` is not valid: use lowercase letters, digits and single hyphens, at most 64 characters"
                ),
            )),
            _ => {}
        }
        match self.description.as_deref() {
            description if blank(description) => findings.push(SkillFinding::new(
                "K001",
                "description",
                "a skill engram needs a `description`: say what the skill does and when to use it"
                    .to_string(),
            )),
            Some(description) if description.chars().count() > SKILL_DESCRIPTION_LIMIT => {
                findings.push(SkillFinding::new(
                    "K002",
                    "description",
                    format!(
                        "the skill `description` has {} characters, more than the {SKILL_DESCRIPTION_LIMIT} a skill may carry",
                        description.chars().count()
                    ),
                ))
            }
            _ => {}
        }
        match self.version.as_deref() {
            version if blank(version) => findings.push(SkillFinding::new(
                "K001",
                "version",
                format!(
                    "a skill engram needs a `version` in the form MAJOR.MINOR.PATCH, such as {FIRST_SKILL_VERSION}"
                ),
            )),
            Some(version) if SkillVersion::parse(version).is_none() => {
                findings.push(SkillFinding::new(
                    "K003",
                    "version",
                    format!(
                        "skill version `{version}` is not MAJOR.MINOR.PATCH: use three numbers such as {FIRST_SKILL_VERSION}"
                    ),
                ))
            }
            _ => {}
        }
        findings.extend(optional_key_findings(
            self.license.as_ref(),
            self.compatibility.as_ref(),
            self.allowed_tools.as_ref(),
            self.metadata_written.as_ref(),
        ));
        findings
    }

    /// The findings that refuse this engram as a new skill: a missing
    /// `name` or `description` (`K001`). A missing version is filled
    /// instead, and every other finding only notes.
    pub fn missing_for_create(&self) -> Vec<SkillFinding> {
        self.findings()
            .into_iter()
            .filter(|f| f.code == "K001" && matches!(f.key, "name" | "description"))
            .collect()
    }

    /// Whether this engram is served on `today`: no findings and a status
    /// and `valid_to` [`is_served_status`] accepts.
    pub fn is_servable(&self, today: Day) -> bool {
        self.findings().is_empty() && is_served_status(&self.status, self.valid_to, today)
    }

    /// The `SKILL.md` this engram is served as. The frontmatter carries only
    /// `name`, `description`, `license`, `compatibility`, `allowed-tools`
    /// and `metadata`, in that order, absent keys skipped; `metadata` opens
    /// with `version` and then holds the engram's own `metadata` keys in
    /// their written order (a `version` among them gives way). The body is
    /// [`rewrite_links_to_skill`]'s, with LF line endings and one trailing
    /// newline. Same input, same bytes.
    pub fn skill_md(&self, domain: &str, addresses: &LinkAddresses) -> String {
        let key = |k: &str| Value::String(k.to_string());
        let mut front = Mapping::new();
        if let Some(name) = &self.name {
            front.insert(key("name"), Value::String(name.clone()));
        }
        if let Some(description) = &self.description {
            front.insert(key("description"), Value::String(description.clone()));
        }
        for (k, v) in [
            ("license", &self.license),
            ("compatibility", &self.compatibility),
            ("allowed-tools", &self.allowed_tools),
        ] {
            if let Some(v) = v {
                front.insert(key(k), v.to_backend());
            }
        }
        let mut metadata = Mapping::new();
        if let Some(version) = &self.version {
            metadata.insert(key("version"), Value::String(version.clone()));
        }
        for (k, v) in &self.metadata {
            if k != "version" {
                metadata.insert(key(k), v.to_backend());
            }
        }
        if !metadata.is_empty() {
            front.insert(key("metadata"), Value::Mapping(metadata));
        }
        let yaml = serde_yaml_ng::to_string(&Value::Mapping(front)).unwrap_or_default();
        let body = rewrite_links_to_skill(
            &self.body,
            &self.path,
            self.name.as_deref().unwrap_or_default(),
            domain,
            addresses,
        )
        .replace("\r\n", "\n");
        format!("---\n{yaml}---\n{}\n", body.trim_end_matches('\n'))
    }
}

/// One link a body rewrite hands to its map.
enum Link<'a> {
    /// A Markdown or HTML link target: decoded, without its `#fragment` or
    /// title.
    Path(&'a str),
    /// A wikilink target as written, without its alias.
    Wiki(&'a str),
}

/// What a link target names, read from an engram at `engram_path`.
enum Target {
    /// A file in the folder of the skill named: its path inside the folder.
    Own(String),
    /// Any other file under `assets/`: its canonical domain-relative path.
    Asset(String),
    /// Another engram's file (`.md`): its domain-relative path.
    Note(String),
    /// A URL, an absolute path, a bare fragment or a path that climbs out of
    /// the domain or names no engram.
    Other,
}

/// `rel` joined onto `folder` with `.` and `..` segments resolved, or
/// `None` when it climbs out of the domain.
fn resolve(folder: &str, rel: &str) -> Option<String> {
    let mut segments: Vec<&str> = folder.split('/').filter(|s| !s.is_empty()).collect();
    for segment in rel.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            other => segments.push(other),
        }
    }
    Some(segments.join("/"))
}

/// The folder of a domain-relative file path, empty at the root.
fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Whether a decoded target is not a domain path at all: empty (a bare
/// fragment), absolute, or a URL (`https:`, `mailto:`, `crystalline:`; a
/// colon before the first slash opens a scheme).
fn is_external(path: &str) -> bool {
    path.is_empty()
        || path.starts_with('/')
        || path.split('/').next().is_some_and(|h| h.contains(':'))
}

/// What the decoded `path` names, read from the engram at `engram_path`
/// whose skill is `name`. An asset target is tried domain-root relative
/// first (`assets/...`), then relative to the engram's folder.
fn classify(path: &str, engram_path: &str, name: &str) -> Target {
    if is_external(path) {
        return Target::Other;
    }
    let path = path.strip_prefix("./").unwrap_or(path);
    let resolved = resolve(folder_of(engram_path), path);
    // Root relative first, with `.` and `..` resolved, so
    // `assets/./skills/n/a.sh` is read as the file it names.
    let rooted = is_under_assets(path)
        .then(|| resolve("", path))
        .flatten()
        .and_then(|p| canonical_asset_path(&p));
    let asset = rooted.or_else(|| resolved.as_deref().and_then(canonical_asset_path));
    if let Some(asset) = asset {
        return match skill_file_of_asset(&asset) {
            Some((owner, rest)) if owner.eq_ignore_ascii_case(name) => {
                Target::Own(rest.to_string())
            }
            _ => Target::Asset(asset),
        };
    }
    match resolved {
        Some(note) if note.to_ascii_lowercase().ends_with(".md") => Target::Note(note),
        _ => Target::Other,
    }
}

/// A link destination with its `#fragment`, escaped for Markdown.
fn written(mut dest: String, fragment: Option<&str>) -> String {
    if let Some(fragment) = fragment {
        dest.push('#');
        dest.push_str(fragment);
    }
    escape_link_url(&dest)
}

/// Escape the characters that would end a Markdown link text early.
fn link_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

/// Walk `body` one line at a time: fenced lines kept as they are, every
/// other line through [`map_line`]. Every byte outside a rewritten target is
/// kept, CR included.
fn map_body(body: &str, map: &dyn Fn(Link<'_>) -> Option<String>) -> String {
    let mut fence = FenceTracker::new();
    let mut out = String::with_capacity(body.len());
    for (index, raw) in body.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        if fence.in_fence(raw.strip_suffix('\r').unwrap_or(raw)) {
            out.push_str(raw);
        } else {
            out.push_str(&map_line(raw, map));
        }
    }
    out
}

/// The kinds of link a line scan stops at.
#[derive(Clone, Copy)]
enum Token {
    /// `[[`
    Wiki,
    /// `](`
    Inline,
    /// `src=` or `href=` with the length of the attribute name and `=`.
    Attribute(usize),
}

/// The first HTML `src=` or `href=` at or after `from` that follows ASCII
/// whitespace and opens a quoted value: its offset and the length of the
/// name with its `=`.
fn next_attribute(line: &str, from: usize) -> Option<(usize, usize)> {
    ["src=", "href="]
        .iter()
        .filter_map(|attribute| {
            line[from..]
                .match_indices(attribute)
                .map(|(at, _)| from + at)
                .find(|&at| {
                    at > 0
                        && line.as_bytes()[at - 1].is_ascii_whitespace()
                        && matches!(
                            line.as_bytes().get(at + attribute.len()),
                            Some(b'"' | b'\'')
                        )
                })
                .map(|at| (at, attribute.len()))
        })
        .min()
}

/// The next link token at or after `from`, by position.
fn next_token(line: &str, from: usize) -> Option<(usize, Token)> {
    let wiki = line[from..].find("[[").map(|at| (from + at, Token::Wiki));
    let inline = line[from..].find("](").map(|at| (from + at, Token::Inline));
    let attribute = next_attribute(line, from).map(|(at, len)| (at, Token::Attribute(len)));
    [wiki, inline, attribute]
        .into_iter()
        .flatten()
        .min_by_key(|(at, _)| *at)
}

/// One body line outside fenced code with every link target put through
/// `map`, which answers the new target or `None` to keep it as written. A
/// reference definition line has its one target mapped; any other line has
/// its inline links and images, its HTML `src` and `href` values and its
/// wikilinks mapped, left to right, except inside inline code. A mapped
/// Markdown target keeps its `#fragment` and title; a mapped wikilink becomes
/// `[label](address)`, the label its alias or else its target, and an
/// embed (`![[Page]]`) loses its `!`, since it names an engram, not a picture.
fn map_line(line: &str, map: &dyn Fn(Link<'_>) -> Option<String>) -> String {
    if let Some((start, end, raw)) = reference_definition(line) {
        let (path, fragment) = decode_target(raw);
        return match map(Link::Path(&path)) {
            Some(dest) => format!(
                "{}{}{}",
                &line[..start],
                written(dest, fragment),
                &line[end..]
            ),
            None => line.to_string(),
        };
    }
    let spans = code_spans(line);
    let in_code = |at: usize| spans.iter().any(|(s, e)| (*s..*e).contains(&at));
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    while let Some((at, token)) = next_token(line, cursor) {
        match token {
            Token::Wiki => {
                let inner = at + 2;
                let Some(close) = line[inner..].find("]]").map(|c| inner + c) else {
                    out.push_str(&line[cursor..inner]);
                    cursor = inner;
                    continue;
                };
                out.push_str(&line[cursor..at]);
                let embed = at > cursor && line.as_bytes()[at - 1] == b'!';
                cursor = close + 2;
                let text = &line[inner..close];
                let (target, alias) = match text.split_once('|') {
                    Some((target, alias)) => (target.trim(), Some(alias.trim())),
                    None => (text.trim(), None),
                };
                let address = if in_code(at) || target.is_empty() || text.contains('[') {
                    None
                } else {
                    map(Link::Wiki(target))
                };
                match address {
                    Some(address) => {
                        // A wikilink resolves to an engram, never a picture:
                        // an embed is served as a plain link.
                        if embed {
                            out.pop();
                        }
                        let label = alias.filter(|a| !a.is_empty()).unwrap_or(target);
                        out.push_str(&format!(
                            "[{}]({})",
                            link_text(label),
                            escape_link_url(&address)
                        ));
                    }
                    None => out.push_str(&line[at..cursor]),
                }
            }
            Token::Inline => {
                let open = at + 2;
                out.push_str(&line[cursor..open]);
                cursor = open;
                if in_code(at) {
                    continue;
                }
                let Some(dest) = read_destination(line, open) else {
                    continue;
                };
                match map(Link::Path(&dest.path)) {
                    Some(target) => {
                        out.push_str(&written(target, dest.fragment));
                        out.push_str(dest.rest);
                    }
                    None => out.push_str(&line[open..dest.close]),
                }
                cursor = dest.close;
            }
            Token::Attribute(len) => {
                let value = at + len + 1;
                let quote = line.as_bytes()[at + len] as char;
                out.push_str(&line[cursor..value]);
                cursor = value;
                if in_code(at) {
                    continue;
                }
                let Some(end) = line[value..].find(quote).map(|e| value + e) else {
                    continue;
                };
                let (path, fragment) = decode_target(&line[value..end]);
                match map(Link::Path(&path)) {
                    Some(mut target) => {
                        if let Some(fragment) = fragment {
                            target.push('#');
                            target.push_str(fragment);
                        }
                        out.push_str(&target);
                    }
                    None => out.push_str(&line[value..end]),
                }
                cursor = end;
            }
        }
    }
    out.push_str(&line[cursor..]);
    out
}

/// The engram link targets in `body` that need an address, in order of
/// first appearance and each once: every wikilink target as written and
/// every relative `.md` link outside `assets/` as its domain-relative path,
/// read from the engram at `engram_path`. Fenced code and inline code are
/// left out.
pub fn engram_link_targets(body: &str, engram_path: &str) -> Vec<String> {
    let found: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let record = |target: String| {
        let mut found = found.borrow_mut();
        if !found.contains(&target) {
            found.push(target);
        }
    };
    map_body(body, &|link| {
        match link {
            Link::Wiki(target) => record(target.to_string()),
            Link::Path(path) => {
                if let Target::Note(note) = classify(path, engram_path, "") {
                    record(note);
                }
            }
        }
        None
    });
    found.into_inner()
}

/// The body of the skill engram at `engram_path` as it is served from the
/// skill `name`'s own folder: a link into `assets/skills/<name>/` becomes
/// relative to the skill (`scripts/check.sh`), a link to any other asset
/// becomes `crystalline://<domain>/assets/...`, and an engram link becomes
/// its address from `addresses`. A URL, an absolute path, a target missing
/// from `addresses` and anything in fenced or inline code stay as written.
pub fn rewrite_links_to_skill(
    body: &str,
    engram_path: &str,
    name: &str,
    domain: &str,
    addresses: &LinkAddresses,
) -> String {
    map_body(body, &|link| match link {
        Link::Wiki(target) => addresses.get(target).cloned(),
        Link::Path(path) => match classify(path, engram_path, name) {
            Target::Own(rest) => Some(rest),
            Target::Asset(asset) => Some(format!("{SCHEME}{domain}/{asset}")),
            Target::Note(note) => addresses.get(&note).cloned(),
            Target::Other => None,
        },
    })
}

/// The body of the skill engram at `engram_path` once its skill is renamed
/// from `old` to `new`: every link into `assets/skills/<old>/` points into
/// `assets/skills/<new>/`, spelled as it was (domain-root or engram
/// relative, in the letter case it was written). A spelling with a `.` or
/// `..` segment after its `assets` segment is written domain-root relative:
/// respelled in place it could still resolve into the old folder
/// (`assets/skills/old/../../skills/old/a.sh`). Every other link stays as
/// written.
pub fn rewrite_skill_folder_links(body: &str, engram_path: &str, old: &str, new: &str) -> String {
    map_body(body, &|link| {
        let Link::Path(path) = link else {
            return None;
        };
        let Target::Own(rest) = classify(path, engram_path, old) else {
            return None;
        };
        let mut segments: Vec<&str> = path.split('/').collect();
        let at = segments.windows(3).position(|w| {
            w[0].eq_ignore_ascii_case("assets")
                && w[1].eq_ignore_ascii_case("skills")
                && w[2].eq_ignore_ascii_case(old)
        });
        match at {
            Some(at)
                if !segments[at..]
                    .iter()
                    .any(|segment| matches!(*segment, "." | "..")) =>
            {
                segments[at + 2] = new;
                Some(segments.join("/"))
            }
            _ => Some(format!("{}{rest}", skill_asset_dir(new))),
        }
    })
}

/// Whether `body`, the body of the skill engram at `engram_path`, links into
/// `assets/skills/<name>/` in any spelling a rename follows
/// ([`rewrite_skill_folder_links`]). Fenced and inline code do not count.
pub fn links_into_skill_folder(body: &str, engram_path: &str, name: &str) -> bool {
    let found = std::cell::Cell::new(false);
    map_body(body, &|link| {
        if let Link::Path(path) = link
            && matches!(classify(path, engram_path, name), Target::Own(_))
        {
            found.set(true);
        }
        None
    });
    found.get()
}

/// Every skill folder `body`, the body of the engram at `engram_path`, links
/// into: `x` for a link to `assets/skills/x/...` in any spelling
/// [`links_into_skill_folder`] reads. Fenced and inline code do not count.
pub fn linked_skill_folders(body: &str, engram_path: &str) -> BTreeSet<String> {
    let found: RefCell<BTreeSet<String>> = RefCell::new(BTreeSet::new());
    map_body(body, &|link| {
        if let Link::Path(path) = link
            && let Target::Asset(asset) = classify(path, engram_path, "")
            && let Some(name) = skill_name_of_asset(&asset)
        {
            found.borrow_mut().insert(name);
        }
        None
    });
    found.into_inner()
}

/// A served `SKILL.md` body adopted as a skill engram named `name`: every
/// skill-relative link (`scripts/check.sh`, `./references/guide.md`) points
/// at `assets/skills/<name>/...`. A URL, an absolute path, a path that
/// climbs (`../x.md`), one already under `assets/`, a link to the skill's
/// own `SKILL.md` and every wikilink stay as written.
pub fn rewrite_links_to_assets(body: &str, name: &str) -> String {
    map_body(body, &|link| {
        let Link::Path(path) = link else {
            return None;
        };
        if is_external(path) || path.starts_with("..") || path.starts_with('#') {
            return None;
        }
        let path = path.strip_prefix("./").unwrap_or(path);
        if is_under_assets(path) {
            return None;
        }
        let inside = resolve("", path).filter(|p| !p.is_empty())?;
        // The skill's own SKILL.md is the engram itself once adopted: no
        // file of that name is uploaded, so the link is left as written.
        if inside == SKILL_MD {
            return None;
        }
        Some(format!("{}{inside}", skill_asset_dir(name)))
    })
}

/// The hint a write gets when it changed what `after` serves but did not
/// raise its version: `None` when there was no skill before, when the served
/// text (its `metadata.version` aside) is unchanged, or when the version
/// went up. A change to a key `SKILL.md` does not carry (tags, status) never
/// hints.
pub fn version_hint(before: Option<&SkillEngram>, after: &SkillEngram) -> Option<String> {
    let before = before?;
    let served = |skill: &SkillEngram| {
        let mut unversioned = skill.clone();
        unversioned.version = None;
        unversioned.skill_md("", &LinkAddresses::new())
    };
    if served(before) == served(after) {
        return None;
    }
    let parse = |skill: &SkillEngram| skill.version.as_deref().and_then(SkillVersion::parse);
    let unraised = match (parse(before), parse(after)) {
        (Some(before), Some(after)) => after <= before,
        (Some(_), None) => true,
        (None, _) => false,
    };
    unraised.then(|| {
        format!(
            "this write changed skill `{}` but its version is still {}: raise version (patch for a fix, minor for new behaviour, major when the way to use the skill changes)",
            after.name.as_deref().unwrap_or_default(),
            after.version.as_deref().unwrap_or_default(),
        )
    })
}

/// The skill engram `skill` of `domain` as it goes over the wire:
/// `skill_md` first, then `files` sorted by path (a `SKILL.md` among them is
/// dropped, the generated one wins).
pub fn served_from_engram(
    domain: &str,
    skill: &SkillEngram,
    skill_md: String,
    files: Vec<SkillFile>,
) -> ServedSkill {
    let mut files: Vec<SkillFile> = files.into_iter().filter(|f| f.path != SKILL_MD).collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.insert(
        0,
        SkillFile {
            path: SKILL_MD.to_string(),
            bytes: skill_md.into_bytes(),
            sha256: None,
        },
    );
    ServedSkill {
        prefix: skill_prefix_for_domain(domain),
        name: skill.name.clone().unwrap_or_default(),
        description: skill.description.clone().unwrap_or_default(),
        origin: SkillOrigin::Engram {
            domain: domain.to_string(),
            permalink: skill.permalink.clone(),
            version: skill.version.clone().unwrap_or_default(),
        },
        files,
    }
}

/// The frontmatter keys an adopted `SKILL.md` carries into the skill
/// engram, in served order. `version` is taken from `metadata.version`.
const ADOPTED_KEYS: [&str; 6] = [
    "name",
    "description",
    "license",
    "compatibility",
    "allowed-tools",
    "metadata",
];

/// What adopting one folder skill writes: the skill engram and the files it
/// uploads. Built by [`adopt_plan`] before anything moves.
#[derive(Debug, Clone, PartialEq)]
pub struct AdoptPlan {
    /// The skill's name, also its folder under `assets/skills/`.
    pub name: String,
    /// The domain-relative folder the engram is written to, without a
    /// trailing slash.
    pub engram_folder: String,
    /// The engram title: the first H1 of `SKILL.md`, else the name.
    pub title: String,
    /// The engram frontmatter besides `type`, `title`, `tags` and `status`:
    /// the carried `SKILL.md` keys plus `version`. A JSON object, so its keys
    /// are sorted, the nested `metadata` mapping too.
    pub metadata: serde_json::Value,
    /// The `SKILL.md` body with its skill-relative links pointed at
    /// `assets/skills/<name>/` ([`rewrite_links_to_assets`]).
    pub body: String,
    /// Every other file of the skill: its attachment path under
    /// `assets/skills/<name>/` and where it is on disk, sorted by path.
    pub files: Vec<(String, std::path::PathBuf)>,
    /// What the adoption changes or leaves out, one sentence each.
    pub notes: Vec<String>,
}

/// The plan for adopting the folder skill `name` at `skill_dir` as a skill
/// engram in `engram_folder`. Every file in the folder is looked at, hidden
/// ones too, because the folder is removed once the engram is written: a
/// file that cannot become an attachment ([`validate_asset_path`](crate::attachment::validate_asset_path)), a file
/// over [`MAX_ATTACHMENT_BYTES`](crate::attachment::MAX_ATTACHMENT_BYTES), a symbolic link and anything else that is
/// not a plain file refuse the plan, each one named. So do a skill over the
/// skill limits ([`over_skill_limits`](crate::served_skill::over_skill_limits)) and a `SKILL.md` whose `name` is not
/// `name` or whose `description` is missing, empty or too long, a skill
/// folder that is itself a symbolic link, and a first heading that gives no
/// file name. A `.DS_Store` or `Thumbs.db` is skipped with a note. A
/// number or a boolean in `metadata` is carried as its text with a note,
/// a key with no value is left out with a note, and a nested `metadata`
/// value refuses the plan.
///
/// `version` is `metadata.version` when it is MAJOR.MINOR.PATCH, else
/// [`FIRST_SKILL_VERSION`] with a note; it is kept once, at the top level,
/// and left out of the carried `metadata` mapping.
pub fn adopt_plan(
    name: &str,
    skill_dir: &std::path::Path,
    engram_folder: &str,
) -> Result<AdoptPlan, String> {
    use crate::attachment::{MAX_ATTACHMENT_BYTES, validate_asset_path};
    use crate::served_skill::over_skill_limits;

    if !is_valid_skill_name(name) {
        return Err(format!(
            "`{name}` is not a valid skill name. Use lowercase letters, digits and single hyphens, at most 64 characters."
        ));
    }
    // The skills scan never serves a folder that is a symbolic link, and
    // removing one afterwards would remove only the link.
    if std::fs::symlink_metadata(skill_dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(format!(
            "the folder of skill `{name}` is a symbolic link. Adopt only a plain folder."
        ));
    }
    let skill_md_path = skill_dir.join(SKILL_MD);
    let text = read_plain_text(&skill_md_path)
        .map_err(|e| format!("cannot read {}: {e}", skill_md_path.display()))?;
    let parts = crate::frontmatter::split_frontmatter(&text)
        .ok_or_else(|| format!("skill `{name}` has a SKILL.md without frontmatter."))?;
    let front: Mapping = serde_yaml_ng::from_str(parts.yaml)
        .map_err(|e| format!("the frontmatter of skill `{name}` is not a YAML mapping: {e}"))?;
    let get = |key: &str| front.get(key);

    match get("name").and_then(Value::as_str) {
        Some(found) if found == name => {}
        Some(found) => {
            return Err(format!(
                "SKILL.md of skill `{name}` has name `{found}`. The name must match the folder name."
            ));
        }
        None => {
            return Err(format!(
                "SKILL.md of skill `{name}` has no name. Add `name: {name}` to its frontmatter."
            ));
        }
    }
    let description = get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if description.is_empty() {
        return Err(format!(
            "SKILL.md of skill `{name}` has no description. Add one to its frontmatter."
        ));
    }
    if description.chars().count() > SKILL_DESCRIPTION_LIMIT {
        return Err(format!(
            "the description of skill `{name}` is longer than {SKILL_DESCRIPTION_LIMIT} characters. Shorten it."
        ));
    }

    // A number or a boolean in `metadata` is carried as its text, so a
    // common `version: 1.0` or `beta: true` does not block the adoption;
    // only a nested value is refused below.
    let mut notes = Vec::new();
    let metadata_text = match get("metadata") {
        Some(Value::Mapping(map)) => {
            let mut carried = Mapping::new();
            for (k, v) in map {
                let key = k.as_str();
                let text = match v {
                    // A key with no value says nothing: it is left out.
                    Value::Null => {
                        notes.push(match key {
                            Some(key) => {
                                format!("metadata key `{key}` has no value, so it is not carried.")
                            }
                            None => "a `metadata` key that is not text is not carried.".to_string(),
                        });
                        continue;
                    }
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                };
                match (key, text) {
                    (Some(key), Some(text)) => {
                        if key != "version" {
                            notes.push(format!(
                                "metadata key `{key}` is carried as the text `{text}`."
                            ));
                        }
                        carried.insert(k.clone(), Value::String(text));
                    }
                    _ => {
                        carried.insert(k.clone(), v.clone());
                    }
                }
            }
            Some(Value::Mapping(carried))
        }
        other => other.cloned(),
    };
    // The engram would not be served with an optional key of the wrong
    // shape, so the folder skill stays until SKILL.md is fixed. A
    // `metadata` that is no mapping is not carried at all (a note below).
    let yaml = |key: &str| get(key).cloned().map(YamlValue::from_backend);
    let shape = optional_key_findings(
        yaml("license").as_ref(),
        yaml("compatibility").as_ref(),
        yaml("allowed-tools").as_ref(),
        metadata_text
            .clone()
            .map(YamlValue::from_backend)
            .filter(|m| m.as_mapping().is_some())
            .as_ref(),
    );
    if !shape.is_empty() {
        return Err(format!(
            "SKILL.md of skill `{name}` has frontmatter a skill engram cannot be served with:\n{}\nFix SKILL.md, then run adopt again.",
            shape
                .iter()
                .map(|f| format!("  - {}", f.message))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }

    let json = |key: &str, value: &Value| {
        serde_json::to_value(value)
            .map_err(|e| format!("the `{key}` of skill `{name}` cannot be carried: {e}"))
    };
    let mut metadata = serde_json::Map::new();
    let mut version = None;
    for key in ADOPTED_KEYS {
        let value = if key == "metadata" {
            metadata_text.as_ref()
        } else {
            get(key)
        };
        let Some(value) = value else {
            continue;
        };
        if key != "metadata" {
            metadata.insert(key.to_string(), json(key, value)?);
            continue;
        }
        let Value::Mapping(map) = value else {
            notes.push("`metadata` is not a mapping, so it is not carried.".to_string());
            continue;
        };
        let mut carried = serde_json::Map::new();
        for (k, v) in map {
            let Some(k) = k.as_str() else {
                notes.push("a `metadata` key that is not text is not carried.".to_string());
                continue;
            };
            if k == "version" {
                version = Some(v.clone());
                continue;
            }
            carried.insert(k.to_string(), json(k, v)?);
        }
        if !carried.is_empty() {
            metadata.insert(key.to_string(), serde_json::Value::Object(carried));
        }
    }
    let version_text = version.as_ref().and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    let version = match version_text {
        Some(v) if SkillVersion::parse(&v).is_some() => v,
        Some(v) => {
            notes.push(format!(
                "metadata.version `{v}` is not MAJOR.MINOR.PATCH, so the engram starts at {FIRST_SKILL_VERSION}."
            ));
            FIRST_SKILL_VERSION.to_string()
        }
        None if version.is_some() => {
            notes.push(format!(
                "metadata.version is not text, so the engram starts at {FIRST_SKILL_VERSION}."
            ));
            FIRST_SKILL_VERSION.to_string()
        }
        None => {
            notes.push(format!(
                "SKILL.md has no metadata.version, so the engram starts at {FIRST_SKILL_VERSION}."
            ));
            FIRST_SKILL_VERSION.to_string()
        }
    };
    metadata.insert("version".to_string(), serde_json::Value::String(version));
    for key in front.keys() {
        let key = key.as_str().unwrap_or("?");
        if !ADOPTED_KEYS.contains(&key) {
            notes.push(format!("frontmatter key `{key}` is not carried."));
        }
    }

    let mut found = Vec::new();
    let mut refused = Vec::new();
    let mut skipped = Vec::new();
    walk_skill_dir(skill_dir, "", &mut found, &mut refused, &mut skipped);
    skipped.sort();
    for rel in skipped {
        notes.push(format!(
            "`{rel}` is a system file, so it is not carried and is removed with the folder."
        ));
    }
    let mut files = Vec::new();
    let mut bytes: u64 = 0;
    for (rel, source, len) in found {
        if rel == SKILL_MD {
            continue;
        }
        let path = format!("{}{rel}", skill_asset_dir(name));
        if let Err(why) = validate_asset_path(&path) {
            refused.push(format!("`{rel}`: {why}"));
            continue;
        }
        if len > MAX_ATTACHMENT_BYTES {
            refused.push(format!(
                "`{rel}`: it is larger than the 10 MiB a file may have"
            ));
            continue;
        }
        bytes += len;
        files.push((path, source));
    }
    if !refused.is_empty() {
        refused.sort();
        return Err(format!(
            "skill `{name}` has files that cannot be adopted:\n{}\nRename or remove them, then run adopt again.",
            refused
                .iter()
                .map(|line| format!("  - {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if let Some(reason) = over_skill_limits(files.len(), bytes) {
        return Err(format!("skill `{name}` {reason}."));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let body = parts.body.trim_start_matches(['\n', '\r']);
    let title = first_h1(body).unwrap_or_else(|| name.to_string());
    let slug = crate::address::slugify(&title);
    if slug.is_empty() || slug.contains('/') {
        return Err(format!(
            "the first heading of skill `{name}`, `{title}`, does not give a file name: it needs letters or digits and no `/`. Change the heading."
        ));
    }
    Ok(AdoptPlan {
        name: name.to_string(),
        engram_folder: engram_folder.trim_matches('/').to_string(),
        title,
        metadata: serde_json::Value::Object(metadata),
        body: rewrite_links_to_assets(body, name),
        files,
        notes,
    })
}

/// The text of the plain file at `path`, read from one handle: on unix the
/// open refuses a symbolic link (`O_NOFOLLOW`) and does not wait on a named
/// pipe (`O_NONBLOCK`); elsewhere the path is checked first. The handle's
/// own metadata must show a plain file.
fn read_plain_text(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read;
    let not_plain = || std::io::Error::other("it is not a plain file");
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        return Err(not_plain());
    }
    let mut file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_plain());
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

/// File names a desktop leaves in a folder on its own: they are never part
/// of a skill, so adopting skips them, names them, and removes them with
/// the folder.
const SYSTEM_FILES: [&str; 2] = [".DS_Store", "Thumbs.db"];

/// Every entry under `dir` at any depth, hidden ones too, except a plain
/// file named one of the [`SYSTEM_FILES`], which goes into `skipped`: a
/// plain file as
/// `(rel, path, size)` into `found`, anything else (a symbolic link, a
/// name that is not UTF-8, an entry that cannot be read) as a reason into
/// `refused`.
fn walk_skill_dir(
    dir: &std::path::Path,
    prefix: &str,
    found: &mut Vec<(String, std::path::PathBuf, u64)>,
    refused: &mut Vec<String>,
    skipped: &mut Vec<String>,
) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            let shown = if prefix.is_empty() { "." } else { prefix };
            refused.push(format!("`{shown}`: cannot be read: {e}"));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                refused.push(format!(
                    "an entry in `{}` cannot be read: {e}",
                    dir.display()
                ));
                continue;
            }
        };
        let raw = entry.file_name();
        let Some(file_name) = raw.to_str() else {
            refused.push(format!(
                "`{prefix}{}`: its name is not UTF-8",
                raw.to_string_lossy()
            ));
            continue;
        };
        let rel = format!("{prefix}{file_name}");
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            // Only a plain file of a system name is skipped: a folder or a
            // link of that name is walked or refused like any other, since
            // the folder is removed afterwards.
            Ok(meta) if meta.is_file() && SYSTEM_FILES.contains(&file_name) => skipped.push(rel),
            Ok(meta) if meta.is_dir() => {
                walk_skill_dir(&path, &format!("{rel}/"), found, refused, skipped);
            }
            Ok(meta) if meta.is_file() => found.push((rel, path, meta.len())),
            Ok(meta) if meta.file_type().is_symlink() => {
                refused.push(format!("`{rel}`: it is a symbolic link"));
            }
            Ok(_) => refused.push(format!("`{rel}`: it is not a plain file")),
            Err(e) => refused.push(format!("`{rel}`: cannot be read: {e}")),
        }
    }
}

/// The text of the first `# ` heading outside fenced code, without closing
/// hashes, or `None` when there is none.
fn first_h1(body: &str) -> Option<String> {
    let mut fences = FenceTracker::new();
    for line in body.lines() {
        if fences.in_fence(line) {
            continue;
        }
        if let Some(rest) = line.strip_prefix("# ") {
            let title = rest.trim().trim_end_matches('#').trim();
            if !title.is_empty() {
                return Some(title.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_skill_folder_in_two_letter_cases_serves_the_exact_one_or_clashes() {
        use super::{SkillFolder, skill_folder_spelling};
        assert_eq!(
            skill_folder_spelling("foo", ["assets/other/x.png"]),
            SkillFolder::Empty
        );
        assert_eq!(
            skill_folder_spelling("foo", ["assets/Skills/Foo/a.sh", "assets/Skills/Foo/b.sh"]),
            SkillFolder::One("assets/Skills/Foo/".to_string())
        );
        let both = [
            "assets/skills/Foo/a.sh",
            "assets/skills/foo/a.sh",
            "assets/skills/food/x",
        ];
        let picked = skill_folder_spelling("foo", both);
        assert_eq!(picked, SkillFolder::One("assets/skills/foo/".to_string()));
        assert!(picked.holds("assets/skills/foo/a.sh"));
        assert!(!picked.holds("assets/skills/Foo/a.sh"));
        let clash =
            skill_folder_spelling("foo", ["assets/skills/FOO/a.sh", "assets/skills/Foo/a.sh"]);
        assert_eq!(
            clash.clash_text().as_deref(),
            Some("`assets/skills/FOO/` and `assets/skills/Foo/`")
        );
        assert!(!clash.holds("assets/skills/Foo/a.sh"));
    }

    use super::*;
    use crate::served_skill::{SkillFile, SkillOrigin};
    use crate::time::Day;

    const SKILL: &str = "---\n\
        type: skill\n\
        title: Release checks\n\
        tags:\n- release\n\
        status: stable\n\
        permalink: agent-skills/release-checks\n\
        recorded_at: 2026-12-01\n\
        salience: 6\n\
        metadata:\n  provision: optional\n  owner: ops\n\
        allowed-tools: Bash Read\n\
        license: MIT\n\
        version: 1.2.0\n\
        description: Runs the release checks\n\
        name: release-checks\n\
        ---\n\n# Release checks\n\nRun [check](../assets/skills/release-checks/scripts/check.sh).\n";

    fn skill() -> SkillEngram {
        SkillEngram::from_source("agent-skills/release-checks.md", SKILL).unwrap()
    }

    fn with(old: &str, new: &str) -> SkillEngram {
        assert!(SKILL.contains(old), "{old}");
        SkillEngram::from_source(
            "agent-skills/release-checks.md",
            &SKILL.replacen(old, new, 1),
        )
        .unwrap()
    }

    fn front_of(md: &str) -> serde_yaml_ng::Mapping {
        let parts = crate::frontmatter::split_frontmatter(md).unwrap();
        serde_yaml_ng::from_str(parts.yaml).unwrap()
    }

    fn keys(map: &serde_yaml_ng::Mapping) -> Vec<String> {
        map.keys()
            .map(|k| k.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn the_author_is_the_writer_of_the_revision() {
        assert_eq!(skill().author, None);
        let written = with(
            "recorded_at: 2026-12-01\n",
            "recorded_at: 2026-12-01\ngenerated:\n  by: claude-code/2.1-for-ada\n  at: 2026-12-01T10:00:00+00:00\n",
        );
        assert_eq!(written.author.as_deref(), Some("claude-code/2.1-for-ada"));
    }

    #[test]
    fn the_asset_dir_and_the_name_of_an_asset_agree() {
        assert_eq!(
            skill_asset_dir("release-checks"),
            "assets/skills/release-checks/"
        );
        assert_eq!(
            skill_name_of_asset("assets/skills/release-checks/scripts/check.sh").as_deref(),
            Some("release-checks")
        );
        assert_eq!(
            skill_file_of_asset("assets/skills/release-checks/scripts/check.sh"),
            Some(("release-checks".to_string(), "scripts/check.sh"))
        );
        assert_eq!(skill_name_of_asset("assets/skills/release-checks"), None);
        assert_eq!(skill_name_of_asset("assets/skills/guide.md"), None);
        assert_eq!(skill_name_of_asset("assets/diagrams/a.png"), None);
        assert!(is_skill_path("assets/skills/x/a.md") && !is_skill_path("assets/skillsets/a.md"));
        // Every letter case of the three segments is the same folder; the
        // name comes back folded.
        for spelled in [
            "Assets/skills/release/a.sh",
            "assets/Skills/release/a.sh",
            "assets/SKILLS/Release/a.sh",
        ] {
            assert_eq!(
                skill_file_of_asset(spelled),
                Some(("release".to_string(), "a.sh")),
                "{spelled}"
            );
            assert!(is_skill_path(spelled), "{spelled}");
        }
        // A folder no skill could be named after belongs to no skill.
        for invalid in [
            "assets/skills/bad_name/a.sh",
            "assets/skills/a--b/a.sh",
            "assets/skills/-a/a.sh",
        ] {
            assert_eq!(skill_name_of_asset(invalid), None, "{invalid}");
        }
        assert_eq!(DEFAULT_SKILL_ENGRAM_FOLDER, "agent-skills/");
        assert_eq!(SKILLS_ASSET_ROOT, "assets/skills/");
        assert_eq!(SKILL_TYPE, "skill");
    }

    #[test]
    fn a_version_is_exactly_three_numbers() {
        assert_eq!(
            SkillVersion::parse("1.2.3"),
            Some(SkillVersion {
                major: 1,
                minor: 2,
                patch: 3
            })
        );
        for bad in [
            "1.2",
            "v1.2.3",
            "1.2.3-rc1",
            "1.2.3.4",
            "01.2.3x",
            "",
            "1..3",
            "+1.2.3",
        ] {
            assert_eq!(SkillVersion::parse(bad), None, "{bad}");
        }
        assert!(SkillVersion::parse("1.10.0") > SkillVersion::parse("1.9.9"));
        assert_eq!(SkillVersion::parse("1.2.3").unwrap().render(), "1.2.3");
        assert!(SkillVersion::parse(FIRST_SKILL_VERSION).is_some());
        // SemVer: no leading zero in a part, other than `0` itself.
        for bad in ["01.2.3", "1.02.0", "1.0.00"] {
            assert_eq!(SkillVersion::parse(bad), None, "{bad}");
        }
        for good in ["0.1.0", "1.0.10", "0.0.0", "10.20.30"] {
            assert!(SkillVersion::parse(good).is_some(), "{good}");
        }
    }

    #[test]
    fn only_current_skills_are_served() {
        let today = Day::from_ymd(2026, 12, 7).unwrap();
        for s in ["stable", "Active", ""] {
            assert!(is_served_status(s, None, today), "{s}");
        }
        for s in ["draft", "Archived", " superseded ", "retired"] {
            assert!(!is_served_status(s, None, today), "{s}");
        }
        assert!(
            is_served_status("stable", Some(today), today),
            "valid_to today is still served"
        );
        assert!(!is_served_status(
            "stable",
            Some(Day::from_ymd(2026, 12, 6).unwrap()),
            today
        ));
    }

    #[test]
    fn a_skill_engram_reads_its_keys_and_only_type_skill_counts() {
        assert_eq!(
            SkillEngram::from_source("a.md", &SKILL.replacen("type: skill", "type: engram", 1)),
            None
        );
        assert_eq!(SkillEngram::from_source("a.md", "no frontmatter"), None);
        let s = skill();
        assert_eq!(s.name.as_deref(), Some("release-checks"));
        assert_eq!(s.description.as_deref(), Some("Runs the release checks"));
        assert_eq!(s.version.as_deref(), Some("1.2.0"));
        assert_eq!(s.status, "stable");
        assert_eq!(s.valid_to, None);
        assert_eq!(s.license, Some(crate::YamlValue::String("MIT".into())));
        assert_eq!(s.permalink, "agent-skills/release-checks");
        assert_eq!(s.path, "agent-skills/release-checks.md");
        assert_eq!(
            s.metadata.keys().collect::<Vec<_>>(),
            ["provision", "owner"]
        );
        assert!(s.body.contains("# Release checks"));
        let dated = with("status: stable\n", "status: stable\nvalid_to: 2026-12-31\n");
        assert_eq!(dated.valid_to, Day::from_ymd(2026, 12, 31));
        // A version YAML reads as a number keeps its text.
        assert_eq!(
            with("version: 1.2.0", "version: 1.0").version.as_deref(),
            Some("1.0")
        );
        // Without a permalink the path decides it.
        let bare = SkillEngram::from_source(
            "agent-skills/Release Checks.md",
            "---\ntype: skill\n---\nbody\n",
        )
        .unwrap();
        assert_eq!(bare.permalink, "agent-skills/release-checks");
    }

    #[test]
    fn findings_name_each_missing_or_malformed_key() {
        assert!(skill().findings().is_empty());
        let bare = SkillEngram::from_source("a.md", "---\ntype: skill\n---\nbody\n").unwrap();
        let codes: Vec<&str> = bare.findings().iter().map(|f| f.code).collect();
        assert_eq!(codes, ["K001", "K001", "K001"]);
        let messages: Vec<String> = bare.findings().into_iter().map(|f| f.message).collect();
        assert!(messages[0].contains("`name`"), "{messages:?}");
        assert!(messages[1].contains("`description`"), "{messages:?}");
        assert!(messages[2].contains("`version`"), "{messages:?}");
        let keys: Vec<&str> = bare.findings().iter().map(|f| f.key).collect();
        assert_eq!(keys, ["name", "description", "version"]);
        // A new skill is refused over the name and the description only.
        let refused: Vec<&str> = bare.missing_for_create().iter().map(|f| f.key).collect();
        assert_eq!(refused, ["name", "description"]);
        assert!(with("version: 1.2.0\n", "").missing_for_create().is_empty());

        let bad_name = with("name: release-checks", "name: Bad_Name");
        assert_eq!(bad_name.findings()[0].code, "K002");
        assert!(bad_name.findings()[0].message.contains("Bad_Name"));

        let long = "d".repeat(1025);
        let bad_description = with(
            "description: Runs the release checks",
            &format!("description: {long}"),
        );
        assert_eq!(bad_description.findings()[0].code, "K002");
        assert!(bad_description.findings()[0].message.contains("1024"));
        let at_limit = with(
            "description: Runs the release checks",
            &format!("description: {}", "d".repeat(1024)),
        );
        assert!(at_limit.findings().is_empty());

        let bad_version = with("version: 1.2.0", "version: 1.0");
        assert_eq!(bad_version.findings()[0].code, "K003");
        assert!(bad_version.findings()[0].message.contains("1.0"));
        // YAML reads `1.10` as the number 1.1; the finding names what was
        // written.
        for (written, named) in [
            ("version: 1.10", "`1.10`"),
            ("version: 1.10 # minor", "`1.10`"),
            ("version: 2", "`2`"),
        ] {
            let found = with("version: 1.2.0", written).findings();
            assert_eq!(found[0].code, "K003", "{written}");
            assert!(found[0].message.contains(named), "{written}: {found:?}");
        }
    }

    /// The codes and messages of `skill`'s findings.
    fn found(skill: &SkillEngram) -> Vec<(&'static str, String)> {
        skill
            .findings()
            .into_iter()
            .map(|f| (f.code, f.message))
            .collect()
    }

    #[test]
    fn the_optional_agent_skills_keys_are_checked_under_k002() {
        // Valid: a string of 1 to 500 characters, a non-empty license,
        // space-separated tools and a mapping of text to text.
        assert!(skill().findings().is_empty(), "{:?}", skill().findings());
        let compat = |value: &str| {
            with(
                "license: MIT\n",
                &format!("license: MIT\ncompatibility: {value}\n"),
            )
        };
        assert!(compat("Needs git").findings().is_empty());
        assert!(compat(&"c".repeat(500)).findings().is_empty());

        // compatibility: too long, empty, not text.
        let long = found(&compat(&"c".repeat(501)));
        assert_eq!(long.len(), 1, "{long:?}");
        assert_eq!(long[0].0, "K002");
        assert!(long[0].1.contains("`compatibility`") && long[0].1.contains("501"));
        let empty = found(&compat("''"));
        assert_eq!(empty[0].0, "K002", "{empty:?}");
        assert!(empty[0].1.contains("`compatibility`"), "{empty:?}");
        let listed = found(&compat("[git]"));
        assert_eq!(listed[0].0, "K002", "{listed:?}");
        assert!(listed[0].1.contains("`compatibility`"), "{listed:?}");

        // license: empty or not text.
        for bad in [
            "license: ''",
            "license: '  '",
            "license: [MIT]",
            "license: 3",
        ] {
            let findings = found(&with("license: MIT", bad));
            assert_eq!(findings.len(), 1, "{bad}: {findings:?}");
            assert_eq!(findings[0].0, "K002", "{bad}");
            assert!(findings[0].1.contains("`license`"), "{bad}: {findings:?}");
        }

        // allowed-tools: a list is not a string.
        let listed = found(&with(
            "allowed-tools: Bash Read",
            "allowed-tools:\n- Bash\n- Read",
        ));
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].0, "K002");
        assert!(
            listed[0].1.contains("`allowed-tools`") && listed[0].1.contains("spaces"),
            "{listed:?}"
        );

        // metadata: not a mapping, or a value that is not text.
        let scalar = found(&with(
            "metadata:\n  provision: optional\n  owner: ops",
            "metadata: optional",
        ));
        assert_eq!(scalar.len(), 1, "{scalar:?}");
        assert_eq!(scalar[0].0, "K002");
        assert!(scalar[0].1.contains("`metadata`"), "{scalar:?}");
        let number = found(&with(
            "  owner: ops",
            "  owner: ops\n  priority: 2\n  team: [a]",
        ));
        assert_eq!(
            number.len(),
            1,
            "the first key that is not text: {number:?}"
        );
        assert!(number[0].1.contains("`priority`"), "{number:?}");
        let nested = found(&with("  owner: ops", "  owner:\n    team: ops"));
        assert!(nested[0].1.contains("`owner`"), "{nested:?}");
        // A metadata.version gives way to the skill's own version when served,
        // so its type is no finding.
        assert!(
            with("  owner: ops", "  owner: ops\n  version: 2")
                .findings()
                .is_empty()
        );
    }

    #[test]
    fn a_skill_with_an_optional_key_finding_is_not_servable() {
        let today = Day::from_ymd(2026, 12, 7).unwrap();
        let listed = with("allowed-tools: Bash Read", "allowed-tools:\n- Bash\n- Read");
        assert!(!listed.is_servable(today));
    }

    #[test]
    fn a_servable_skill_has_no_findings_and_a_current_status() {
        let today = Day::from_ymd(2026, 12, 7).unwrap();
        assert!(skill().is_servable(today));
        assert!(!with("status: stable", "status: draft").is_servable(today));
        assert!(!with("version: 1.2.0", "version: 1.0").is_servable(today));
    }

    #[test]
    fn links_are_rewritten_for_serving() {
        let body = "Run [check](../assets/skills/release-checks/scripts/check.sh) or [the same](assets/skills/release-checks/scripts/check.sh#top).\n\
                    See [other](assets/skills/other/x.sh), [pic](assets/pic.png), [[Release Notes]] and [n](../notes/howto.md).\n\
                    [ref]: ../assets/skills/release-checks/references/guide.md\n\
                    <img src=\"../assets/skills/release-checks/img/flow.png\">\n\
                    [[Unknown Page]] [web](https://x.y/a.sh)\n\
                    ```\n[fenced](assets/skills/release-checks/scripts/check.sh)\n```\n";
        let addresses = LinkAddresses::from([
            (
                "Release Notes".into(),
                "crystalline://eng/release-notes".into(),
            ),
            (
                "notes/howto.md".into(),
                "crystalline://eng/notes/howto".into(),
            ),
        ]);
        let out = rewrite_links_to_skill(
            body,
            "agent-skills/release-checks.md",
            "release-checks",
            "eng",
            &addresses,
        );
        assert!(
            out.contains("[check](scripts/check.sh)")
                && out.contains("[the same](scripts/check.sh#top)"),
            "{out}"
        );
        assert!(
            out.contains("[ref]: references/guide.md") && out.contains("src=\"img/flow.png\""),
            "{out}"
        );
        assert!(
            out.contains("(crystalline://eng/assets/skills/other/x.sh)")
                && out.contains("(crystalline://eng/assets/pic.png)"),
            "{out}"
        );
        assert!(
            out.contains("[Release Notes](crystalline://eng/release-notes)"),
            "{out}"
        );
        assert!(out.contains("[n](crystalline://eng/notes/howto)"), "{out}");
        assert!(
            out.contains("[[Unknown Page]]") && out.contains("(https://x.y/a.sh)"),
            "unresolved and external links stay: {out}"
        );
        assert!(
            out.contains("[fenced](assets/skills/release-checks/scripts/check.sh)"),
            "fenced code is left alone: {out}"
        );
        assert_eq!(
            engram_link_targets(body, "agent-skills/release-checks.md"),
            ["Release Notes", "notes/howto.md", "Unknown Page"]
        );
    }

    #[test]
    fn rewriting_keeps_aliases_titles_code_spans_and_line_endings() {
        let body = "[[Release Notes|the notes]] `[x](assets/skills/n/a.sh)` [t](assets/skills/n/a.sh \"Title\")\r\n";
        let addresses = LinkAddresses::from([(
            "Release Notes".into(),
            "crystalline://eng/release-notes".into(),
        )]);
        let out = rewrite_links_to_skill(body, "agent-skills/n.md", "n", "eng", &addresses);
        assert_eq!(
            out,
            "[the notes](crystalline://eng/release-notes) `[x](assets/skills/n/a.sh)` [t](a.sh \"Title\")\r\n"
        );
    }

    #[test]
    fn a_resolved_embed_of_an_engram_is_served_as_a_plain_link() {
        let body = "![[Release Notes]] ![[Release Notes|notes]] ![[Unknown Page]] ![flow](assets/skills/n/img/flow.png)\n";
        let addresses = LinkAddresses::from([(
            "Release Notes".into(),
            "crystalline://eng/release-notes".into(),
        )]);
        let out = rewrite_links_to_skill(body, "agent-skills/n.md", "n", "eng", &addresses);
        assert_eq!(
            out,
            "[Release Notes](crystalline://eng/release-notes) [notes](crystalline://eng/release-notes) ![[Unknown Page]] ![flow](img/flow.png)\n"
        );
    }

    #[test]
    fn a_rename_follows_every_spelling_classify_reads_as_own() {
        let out = rewrite_skill_folder_links(
            "[a](ASSETS/skills/old/a.sh) [b](../Assets/skills/old/b.sh) [d](assets/./skills/old/d.sh) [e](assets/x/../skills/old/e.sh)",
            "agent-skills/x.md",
            "old",
            "new",
        );
        assert_eq!(
            out,
            "[a](ASSETS/skills/new/a.sh) [b](../Assets/skills/new/b.sh) [d](assets/skills/new/d.sh) [e](assets/skills/new/e.sh)"
        );
    }

    #[test]
    fn linked_skill_folders_names_every_folder_a_body_links_into() {
        let body = "[a](../assets/skills/one/a.sh) [b](assets/skills/two/b.sh) [c](assets/x.png) `[d](assets/skills/three/d.sh)`";
        let found = linked_skill_folders(body, "agent-skills/x.md");
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            ["one".to_string(), "two".to_string()]
        );
    }

    #[test]
    fn links_into_a_skill_folder_are_found_in_every_spelling_outside_code() {
        let at = "agent-skills/x.md";
        assert!(links_into_skill_folder(
            "[a](../assets/skills/one/a.sh)",
            at,
            "one"
        ));
        assert!(links_into_skill_folder(
            "[a](ASSETS/skills/one/a.sh)",
            at,
            "one"
        ));
        assert!(!links_into_skill_folder(
            "[a](assets/skills/onex/a.sh)",
            at,
            "one"
        ));
        assert!(!links_into_skill_folder(
            "`[a](assets/skills/one/a.sh)`",
            at,
            "one"
        ));
        assert!(!links_into_skill_folder(
            "```\n[a](assets/skills/one/a.sh)\n```\n",
            at,
            "one"
        ));
        assert!(!links_into_skill_folder("No links here.", at, "one"));
        // The `skills` segment and the name in another letter case name the
        // same folder.
        for spelled in [
            "[a](assets/Skills/one/a.sh)",
            "[a](assets/skills/One/a.sh)",
            "[a](../Assets/SKILLS/ONE/a.sh)",
        ] {
            assert!(links_into_skill_folder(spelled, at, "one"), "{spelled}");
        }
        assert_eq!(
            linked_skill_folders("[a](assets/Skills/Two/a.sh)", at)
                .into_iter()
                .collect::<Vec<_>>(),
            ["two".to_string()]
        );
    }

    #[test]
    fn a_rename_writes_a_link_with_dot_segments_inside_the_folder_from_the_root() {
        let out = rewrite_skill_folder_links(
            "[a](assets/skills/old/../../skills/old/a.sh) [b](../assets/skills/old/./b.sh) [c](assets/Skills/Old/c.sh)",
            "agent-skills/x.md",
            "old",
            "new",
        );
        assert_eq!(
            out,
            "[a](assets/skills/new/a.sh) [b](assets/skills/new/b.sh) [c](assets/Skills/new/c.sh)"
        );
    }

    #[test]
    fn a_rename_rewrites_only_the_own_folder_links() {
        let out = rewrite_skill_folder_links(
            "[a](assets/skills/old/a.sh) [b](../assets/skills/old/b.sh) [c](assets/skills/older/c.sh) <img src=\"assets/skills/old/i.png\">\n```\n[f](assets/skills/old/a.sh)\n```\n",
            "agent-skills/x.md",
            "old",
            "new",
        );
        assert!(
            out.contains("(assets/skills/new/a.sh)")
                && out.contains("(../assets/skills/new/b.sh)")
                && out.contains("(assets/skills/older/c.sh)")
                && out.contains("src=\"assets/skills/new/i.png\"")
                && out.contains("[f](assets/skills/old/a.sh)"),
            "{out}"
        );
    }

    #[test]
    fn rewriting_back_is_the_inverse_for_skill_relative_links() {
        let body = "[check](scripts/check.sh) [web](https://x.y/a.sh) [abs](/etc/x) [up](../x.md) [dot](./references/guide.md#a) [[Page]]";
        let out = rewrite_links_to_assets(body, "n");
        assert!(
            out.contains("[check](assets/skills/n/scripts/check.sh)"),
            "{out}"
        );
        assert!(
            out.contains("[dot](assets/skills/n/references/guide.md#a)"),
            "{out}"
        );
        assert!(
            out.contains("(https://x.y/a.sh)")
                && out.contains("(/etc/x)")
                && out.contains("(../x.md)")
                && out.contains("[[Page]]"),
            "{out}"
        );
        let served =
            rewrite_links_to_skill(&out, "agent-skills/n.md", "n", "eng", &LinkAddresses::new());
        assert!(served.contains("[check](scripts/check.sh)"), "{served}");
    }

    #[test]
    fn the_generated_skill_md_has_a_fixed_key_order_and_the_version_in_metadata() {
        let skill = skill();
        let md = skill.skill_md("eng", &LinkAddresses::new());
        let front = front_of(&md);
        assert_eq!(
            keys(&front),
            [
                "name",
                "description",
                "license",
                "allowed-tools",
                "metadata"
            ]
        );
        let metadata = front["metadata"].as_mapping().unwrap();
        assert_eq!(keys(metadata), ["version", "provision", "owner"]);
        assert_eq!(front["metadata"]["version"].as_str(), Some("1.2.0"));
        for absent in [
            "tags:",
            "permalink:",
            "salience",
            "status:",
            "title:",
            "recorded_at",
        ] {
            assert!(!md.contains(absent), "{absent} in {md}");
        }
        let body = crate::frontmatter::split_frontmatter(&md).unwrap().body;
        assert!(body.contains("scripts/check.sh") && !body.contains("assets/skills/"));
        assert!(md.ends_with(".\n") && !md.ends_with("\n\n"));
        let parsed = crate::served_skill::skill_frontmatter(&md).expect("Part 1 reads it");
        assert_eq!(parsed["name"], "release-checks");
        assert_eq!(parsed["description"], "Runs the release checks");
        assert_eq!(parsed["metadata"]["version"], "1.2.0");
        assert_eq!(
            skill.skill_md("eng", &LinkAddresses::new()),
            md,
            "same input, same bytes"
        );
        // A version YAML would read as a number is quoted, and a `version`
        // the engram's own metadata carries gives way to the engram's.
        let quoted =
            with("version: 1.2.0", "version: '1.0'").skill_md("eng", &LinkAddresses::new());
        assert_eq!(
            front_of(&quoted)["metadata"]["version"].as_str(),
            Some("1.0")
        );
        let shadow = with("  owner: ops\n", "  owner: ops\n  version: 9.9.9\n")
            .skill_md("eng", &LinkAddresses::new());
        assert_eq!(
            front_of(&shadow)["metadata"]["version"].as_str(),
            Some("1.2.0")
        );
        assert_eq!(
            keys(front_of(&shadow)["metadata"].as_mapping().unwrap()),
            ["version", "provision", "owner"]
        );
        // CRLF bodies are served with LF.
        let crlf = SkillEngram::from_source(
            "agent-skills/release-checks.md",
            &SKILL.replace('\n', "\r\n"),
        )
        .unwrap()
        .skill_md("eng", &LinkAddresses::new());
        assert_eq!(crlf, md);
    }

    #[test]
    fn the_version_hint_fires_only_for_a_change_without_a_raise() {
        let before = skill();
        assert_eq!(version_hint(None, &before), None);
        assert_eq!(version_hint(Some(&before), &skill()), None);
        let changed = with("# Release checks", "# Release checks, now faster");
        let hint = version_hint(Some(&before), &changed).expect("a hint");
        assert!(
            hint.contains("release-checks") && hint.contains("1.2.0"),
            "{hint}"
        );
        let raised = SkillEngram::from_source(
            "agent-skills/release-checks.md",
            &SKILL
                .replacen("# Release checks", "# Release checks, now faster", 1)
                .replacen("version: 1.2.0", "version: 1.2.1", 1),
        )
        .unwrap();
        assert_eq!(version_hint(Some(&before), &raised), None);
        let not_served = with("tags:\n- release\n", "tags:\n- ops\n");
        assert_eq!(version_hint(Some(&before), &not_served), None);
        let status = with("status: stable", "status: draft");
        assert_eq!(version_hint(Some(&before), &status), None);
        let lowered = SkillEngram::from_source(
            "agent-skills/release-checks.md",
            &SKILL
                .replacen("# Release checks", "# Release checks, now faster", 1)
                .replacen("version: 1.2.0", "version: 1.1.9", 1),
        )
        .unwrap();
        assert!(version_hint(Some(&before), &lowered).is_some());
        let broken = SkillEngram::from_source(
            "agent-skills/release-checks.md",
            &SKILL
                .replacen("# Release checks", "# Release checks, now faster", 1)
                .replacen("version: 1.2.0", "version: 1.3", 1),
        )
        .unwrap();
        assert!(version_hint(Some(&before), &broken).is_some());
    }

    #[test]
    fn a_served_engram_skill_has_skill_md_first_and_files_by_path() {
        let skill = skill();
        let md = skill.skill_md("eng", &LinkAddresses::new());
        let file = |path: &str| SkillFile {
            path: path.to_string(),
            bytes: path.as_bytes().to_vec(),
            sha256: Some(format!("sha256:{path}")),
        };
        let served =
            served_from_engram("eng", &skill, md.clone(), vec![file("b.sh"), file("a.sh")]);
        let paths: Vec<&str> = served.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["SKILL.md", "a.sh", "b.sh"]);
        assert_eq!(served.files[0].sha256, None);
        assert_eq!(served.files[0].bytes, md.as_bytes());
        assert_eq!(
            served.origin,
            SkillOrigin::Engram {
                domain: "eng".into(),
                permalink: "agent-skills/release-checks".into(),
                version: "1.2.0".into(),
            }
        );
        assert_eq!(served.prefix, "domain/eng");
        assert_eq!(served.name, "release-checks");
        assert_eq!(served.description, "Runs the release checks");
        assert_eq!(served.uri(), "skill://domain/eng/release-checks/SKILL.md");
        assert_eq!(served.version().as_deref(), Some("1.2.0"));
        assert!(served.is_optional());
    }

    /// A folder skill `n` in a temp dir: `SKILL.md` with `front` as its
    /// frontmatter and `body`, plus every `(rel, bytes)` in `files`.
    fn skill_dir(front: &str, body: &str, files: &[(&str, &[u8])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("SKILL.md"),
            format!("---\n{front}---\n{body}"),
        )
        .unwrap();
        for (rel, bytes) in files {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        dir
    }

    #[test]
    fn an_adopt_plan_maps_files_and_rewrites_links() {
        let dir = skill_dir(
            "name: n\ndescription: Checks things\nlicense: MIT\n",
            "\n# Release checks\n\nRun [check](scripts/check.sh) and [web](https://example.com).\n",
            &[("scripts/check.sh", b"echo ok\n")],
        );
        let plan = adopt_plan("n", dir.path(), "agent-skills").unwrap();
        assert_eq!(plan.name, "n");
        assert_eq!(plan.engram_folder, "agent-skills");
        assert_eq!(plan.title, "Release checks");
        assert!(
            plan.body
                .contains("[check](assets/skills/n/scripts/check.sh)"),
            "{}",
            plan.body
        );
        assert!(plan.body.contains("[web](https://example.com)"));
        assert!(!plan.body.starts_with('\n'));
        let files: Vec<&str> = plan.files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(files, ["assets/skills/n/scripts/check.sh"]);
        assert_eq!(plan.files[0].1, dir.path().join("scripts/check.sh"));
        assert_eq!(plan.metadata["name"], "n");
        assert_eq!(plan.metadata["description"], "Checks things");
        assert_eq!(plan.metadata["license"], "MIT");
        assert!(plan.metadata.get("type").is_none());
    }

    #[test]
    fn an_adopt_plan_title_falls_back_to_the_name() {
        let dir = skill_dir("name: n\ndescription: d\n", "\nNo heading here.\n", &[]);
        let plan = adopt_plan("n", dir.path(), "agent-skills").unwrap();
        assert_eq!(plan.title, "n");
        assert!(plan.files.is_empty());
    }

    #[test]
    fn an_adopt_plan_keeps_a_valid_version_and_defaults_to_1_0_0() {
        let kept = skill_dir(
            "name: n\ndescription: d\nmetadata:\n  zeta: 1\n  version: 2.3.4\n  alpha: two\n  beta: true\n  empty:\n  1:\n",
            "\nBody.\n",
            &[],
        );
        let plan = adopt_plan("n", kept.path(), "agent-skills").unwrap();
        assert_eq!(plan.metadata["version"], "2.3.4");
        let carried = plan.metadata["metadata"].as_object().unwrap();
        assert!(carried.get("version").is_none(), "{carried:?}");
        assert_eq!(carried.get("zeta"), Some(&serde_json::json!("1")));
        assert_eq!(carried.get("alpha"), Some(&serde_json::json!("two")));
        // A number or a boolean is carried as text, with a note.
        assert_eq!(carried.get("beta"), Some(&serde_json::json!("true")));
        for key in ["`zeta`", "`beta`"] {
            assert!(
                plan.notes
                    .iter()
                    .any(|n| n.contains(key) && n.contains("text")),
                "{key}: {:?}",
                plan.notes
            );
        }
        // A key with no value is left out, with a note.
        assert!(carried.get("empty").is_none(), "{carried:?}");
        assert!(
            plan.notes.iter().any(|n| n.contains("`empty`")),
            "{:?}",
            plan.notes
        );
        // So is a key that is not text, with its note, even with no value.
        assert!(
            plan.notes.iter().any(|n| n.contains("not text")),
            "{:?}",
            plan.notes
        );
        // JSON sorts the keys (serde_json's preserve_order is off in this
        // workspace), so the engram holds them alphabetically, not as written.
        let order: Vec<&str> = carried.keys().map(String::as_str).collect();
        assert_eq!(order, ["alpha", "beta", "zeta"]);

        for front in [
            "name: n\ndescription: d\n",
            "name: n\ndescription: d\nmetadata:\n  version: v1.2\n",
        ] {
            let dir = skill_dir(front, "\nBody.\n", &[]);
            let plan = adopt_plan("n", dir.path(), "agent-skills").unwrap();
            assert_eq!(plan.metadata["version"], "1.0.0", "{front}");
            assert!(plan.metadata.get("metadata").is_none(), "{front}");
            assert!(
                plan.notes.iter().any(|n| n.contains("1.0.0")),
                "{front}: {:?}",
                plan.notes
            );
        }
    }

    #[test]
    fn an_adopt_plan_refuses_files_that_cannot_be_attachments() {
        let dir = skill_dir(
            "name: n\ndescription: d\n",
            "\nBody.\n",
            &[
                ("tool.exe", b"MZ"),
                (".hidden", b"x"),
                ("scripts/ok.sh", b"echo\n"),
            ],
        );
        let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
        assert!(err.contains("tool.exe"), "{err}");
        assert!(err.contains(".hidden"), "{err}");
        assert!(!err.contains("ok.sh"), "{err}");
    }

    #[test]
    fn an_adopt_plan_refuses_a_skill_md_it_cannot_carry() {
        let cases = [
            ("description: d\n", "name"),
            ("name: other\ndescription: d\n", "other"),
            ("name: n\n", "description"),
            ("name: n\ndescription: \"\"\n", "description"),
        ];
        for (front, named) in cases {
            let dir = skill_dir(front, "\nBody.\n", &[]);
            let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
            assert!(err.contains(named), "{front}: {err}");
        }
        let long = format!("name: n\ndescription: {}\n", "x".repeat(1025));
        let dir = skill_dir(&long, "\nBody.\n", &[]);
        let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
        assert!(err.contains("1024"), "{err}");

        let dir = skill_dir("name: N_bad\ndescription: d\n", "\nBody.\n", &[]);
        assert!(adopt_plan("N_bad", dir.path(), "agent-skills").is_err());

        // An optional key the engram could not be served with.
        let dir = skill_dir(
            "name: n\ndescription: d\nallowed-tools:\n- Bash\n",
            "\nBody.\n",
            &[],
        );
        let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
        assert!(err.contains("`allowed-tools`"), "{err}");
        // A nested metadata value is refused; a number or a boolean is not.
        for nested in ["team: [a]", "team:\n    lead: ann"] {
            let dir = skill_dir(
                &format!("name: n\ndescription: d\nmetadata:\n  priority: 2\n  {nested}\n"),
                "\nBody.\n",
                &[],
            );
            let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
            assert!(err.contains("`team`"), "{nested}: {err}");
            assert!(!err.contains("`priority`"), "{nested}: {err}");
        }
    }

    /// A SKILL.md that is a named pipe or a symbolic link is refused at
    /// once: the plan never waits on a pipe or reads through a link.
    #[cfg(unix)]
    #[test]
    fn an_adopt_plan_refuses_a_skill_md_that_is_no_plain_file() {
        let dir = skill_dir("name: n\ndescription: d\n", "\nBody.\n", &[]);
        let skill_md = dir.path().join("SKILL.md");
        let real = dir.path().join("real.md");
        std::fs::rename(&skill_md, &real).unwrap();
        std::os::unix::fs::symlink(&real, &skill_md).unwrap();
        let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
        assert!(err.contains("cannot read"), "{err}");

        std::fs::remove_file(&skill_md).unwrap();
        let c_path = std::ffi::CString::new(skill_md.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let path = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(adopt_plan("n", &path, "agent-skills").map(|_| ()));
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the plan hung on a named pipe");
        let err = result.unwrap_err();
        assert!(err.contains("not a plain file"), "{err}");
    }

    #[test]
    fn an_adopt_plan_refuses_a_skill_over_the_limits() {
        let dir = skill_dir("name: n\ndescription: d\n", "\nBody.\n", &[]);
        for i in 0..=crate::served_skill::SKILL_FILE_LIMIT {
            std::fs::write(dir.path().join(format!("f{i}.txt")), b"x").unwrap();
        }
        let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
        assert!(err.contains("512"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn an_adopt_plan_refuses_a_symbolic_link() {
        let dir = skill_dir("name: n\ndescription: d\n", "\nBody.\n", &[("a.txt", b"x")]);
        std::os::unix::fs::symlink(dir.path().join("a.txt"), dir.path().join("b.txt")).unwrap();
        let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
        assert!(err.contains("b.txt"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn an_adopt_plan_refuses_a_skill_folder_that_is_a_symbolic_link() {
        let dir = skill_dir("name: n\ndescription: d\n", "\nBody.\n", &[]);
        let outside = tempfile::tempdir().unwrap();
        let link = outside.path().join("n");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        let err = adopt_plan("n", &link, "agent-skills").unwrap_err();
        assert!(err.contains("symbolic link"), "{err}");
    }

    #[test]
    fn an_adopt_plan_refuses_a_title_without_a_usable_slug() {
        for heading in ["# ???", "# a/b"] {
            let dir = skill_dir(
                "name: n\ndescription: d\n",
                &format!("\n{heading}\n\nBody.\n"),
                &[],
            );
            let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
            assert!(err.contains("heading"), "{heading}: {err}");
        }
    }

    #[test]
    fn an_adopt_plan_leaves_links_to_skill_md_as_written() {
        let dir = skill_dir(
            "name: n\ndescription: d\n",
            "\nSee [this](SKILL.md), [again](./SKILL.md) and [x](scripts/x.sh).\n",
            &[("scripts/x.sh", b"x")],
        );
        let plan = adopt_plan("n", dir.path(), "agent-skills").unwrap();
        assert!(plan.body.contains("[this](SKILL.md)"), "{}", plan.body);
        assert!(plan.body.contains("[again](./SKILL.md)"), "{}", plan.body);
        assert!(
            plan.body.contains("[x](assets/skills/n/scripts/x.sh)"),
            "{}",
            plan.body
        );
    }

    #[test]
    fn an_adopt_plan_skips_system_files_and_names_them() {
        let dir = skill_dir(
            "name: n\ndescription: d\n",
            "\nBody.\n",
            &[
                (".DS_Store", b"x"),
                ("scripts/Thumbs.db", b"x"),
                ("scripts/x.sh", b"x"),
            ],
        );
        let plan = adopt_plan("n", dir.path(), "agent-skills").unwrap();
        let files: Vec<&str> = plan.files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(files, ["assets/skills/n/scripts/x.sh"]);
        assert!(
            plan.notes.iter().any(|n| n.contains("`.DS_Store`")),
            "{:?}",
            plan.notes
        );
        assert!(
            plan.notes.iter().any(|n| n.contains("`scripts/Thumbs.db`")),
            "{:?}",
            plan.notes
        );
    }

    #[test]
    fn an_adopt_plan_walks_a_folder_named_like_a_system_file() {
        let dir = skill_dir(
            "name: n\ndescription: d\n",
            "\nBody.\n",
            &[("Thumbs.db/x.txt", b"x")],
        );
        let plan = adopt_plan("n", dir.path(), "agent-skills").unwrap();
        let files: Vec<&str> = plan.files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(files, ["assets/skills/n/Thumbs.db/x.txt"]);
        assert!(
            plan.notes.iter().all(|n| !n.contains("system file")),
            "{:?}",
            plan.notes
        );

        let dir = skill_dir(
            "name: n\ndescription: d\n",
            "\nBody.\n",
            &[(".DS_Store/x.txt", b"x")],
        );
        let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
        assert!(err.contains(".DS_Store/x.txt"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn an_adopt_plan_refuses_a_link_named_like_a_system_file() {
        let dir = skill_dir("name: n\ndescription: d\n", "\nBody.\n", &[("a.txt", b"x")]);
        std::os::unix::fs::symlink(dir.path().join("a.txt"), dir.path().join("Thumbs.db")).unwrap();
        let err = adopt_plan("n", dir.path(), "agent-skills").unwrap_err();
        assert!(err.contains("`Thumbs.db`: it is a symbolic link"), "{err}");
    }
}

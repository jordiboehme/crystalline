//! A served skill: one skill exactly as it goes over the wire to an agent,
//! with its files (`SKILL.md` first) and the bytes each file is served as.
//! Built-ins come from [`SKILL_ASSETS`]; a domain's skills are its skill
//! engrams (built by `crate::skill_engram::served_from_engram`) and the
//! `skills` folder its MANIFEST declares under `## Provisioning`, read
//! through the same provisioning scan that installs them. This module is the
//! one place the `skill://` URI rule lives: [`ServedSkill::uri`],
//! [`ServedSkill::file_uri`], [`ServedSkill::directory_uri`],
//! [`parse_skill_uri`] and [`parse_skill_dir_uri`] build and read every
//! form, built-ins under the fixed word `builtin` and domain skills under
//! `domain/<domain>`, so no domain name can clash with a built-in.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::{Map, Value};

use crate::attachment::attachment_mime;
use crate::config::{DomainEntry, Provision};
use crate::frontmatter::split_frontmatter;
use crate::manifest::ArtifactType;
use crate::provision::{resolve_source_roots, sha256_hex, skill_folders};
use crate::skills::SKILL_ASSETS;

/// Where a served skill comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillOrigin {
    /// Compiled into the binary ([`SKILL_ASSETS`]).
    BuiltIn,
    /// A domain's `skills/` folder from `## Provisioning` (compatibility mode).
    Folder { domain: String },
    /// A skill engram.
    Engram {
        domain: String,
        permalink: String,
        version: String,
    },
}

/// One file of a served skill, path relative to the skill root (`SKILL.md`,
/// `scripts/check.sh`). `sha256` is `sha256:<hex>` when the store already
/// knows the digest, else `None` and computed from `bytes` when needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    pub path: String,
    pub bytes: Vec<u8>,
    pub sha256: Option<String>,
}

impl SkillFile {
    /// The file's digest as `sha256:<hex>`: the known one, else computed.
    fn digest(&self) -> String {
        match &self.sha256 {
            Some(known) => known.clone(),
            None => format!("sha256:{}", sha256_hex(&self.bytes)),
        }
    }
}

/// One skill exactly as it goes over the wire: `SKILL.md` first in `files`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedSkill {
    /// URI prefix before the name: `builtin` for built-ins, `domain/<domain>`
    /// otherwise.
    pub prefix: String,
    /// Frontmatter `name`; the last URI segment before the file.
    pub name: String,
    pub description: String,
    pub origin: SkillOrigin,
    pub files: Vec<SkillFile>,
}

/// The URI prefix of every built-in skill.
pub const BUILT_IN_SKILL_PREFIX: &str = "builtin";
/// The most files one skill may carry; a skill with more is not served.
pub const SKILL_FILE_LIMIT: usize = 512;
/// The most bytes one skill may carry in total; a skill with more is not
/// served.
pub const SKILL_BYTE_LIMIT: u64 = 16 * 1024 * 1024;

/// The bytes a URI segment keeps as they are: ASCII alphanumerics and
/// `-._~`; every other byte is percent-encoded, uppercase.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

const SCHEME: &str = "skill://";
const DOMAIN_WORD: &str = "domain";
const SKILL_MD: &str = "SKILL.md";
/// The consolidated Claude Desktop skill, which ships as its own zip and is
/// never served as a skill of its own.
const CONSOLIDATED: &str = "crystalline-intelligence";

impl ServedSkill {
    /// The served `SKILL.md` as text. The constructors in this module put it
    /// first and only accept UTF-8.
    pub fn skill_md(&self) -> &str {
        self.files
            .first()
            .and_then(|f| std::str::from_utf8(&f.bytes).ok())
            .unwrap_or_default()
    }

    /// `skill://<prefix>/<name>/SKILL.md`, each segment encoded.
    pub fn uri(&self) -> String {
        self.file_uri(SKILL_MD)
    }

    /// `skill://<prefix>/<name>/<path>`, each segment encoded.
    pub fn file_uri(&self, path: &str) -> String {
        let mut uri = self.directory_uri("");
        for segment in path.split('/') {
            uri.push('/');
            uri.push_str(&encode(segment));
        }
        uri
    }

    /// The URI of a folder inside the skill: `""` gives
    /// `skill://<prefix>/<name>`, `"scripts"` gives `.../<name>/scripts`.
    /// Never a trailing slash.
    pub fn directory_uri(&self, dir: &str) -> String {
        let mut uri = String::from(SCHEME);
        let mut segments = Vec::new();
        match self.prefix.split_once('/') {
            Some((word, rest)) => {
                segments.push(word);
                segments.push(rest);
            }
            None => segments.push(&self.prefix),
        }
        segments.push(&self.name);
        segments.extend(dir.split('/').filter(|s| !s.is_empty()));
        let encoded: Vec<String> = segments.iter().map(|s| encode(s)).collect();
        uri.push_str(&encoded.join("/"));
        uri
    }

    /// The provisioning key: `skills/<name>`.
    pub fn provision_key(&self) -> String {
        format!("{}/{}", ArtifactType::Skills.id(), self.name)
    }

    /// Whether the served frontmatter says `metadata: { provision: optional }`.
    pub fn is_optional(&self) -> bool {
        self.frontmatter()
            .get("metadata")
            .and_then(|m| m.get("provision"))
            .and_then(Value::as_str)
            == Some("optional")
    }

    /// The file at `path` inside the skill.
    pub fn file(&self, path: &str) -> Option<&SkillFile> {
        self.files.iter().find(|f| f.path == path)
    }

    /// The frontmatter of the served `SKILL.md`, empty when it has none.
    pub fn frontmatter(&self) -> Map<String, Value> {
        skill_frontmatter(self.skill_md()).unwrap_or_default()
    }

    /// The skill's version: the binary's for a built-in, the engram's for a
    /// skill engram, frontmatter `metadata.version` for a folder skill.
    pub fn version(&self) -> Option<String> {
        match &self.origin {
            SkillOrigin::BuiltIn => Some(crate::VERSION.to_string()),
            SkillOrigin::Engram { version, .. } => Some(version.clone()),
            SkillOrigin::Folder { .. } => {
                match self.frontmatter().get("metadata")?.get("version")? {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                }
            }
        }
    }

    /// `<name>` for a built-in, `<domain>/<name>` for a domain skill.
    pub fn qualified_name(&self) -> String {
        match &self.origin {
            SkillOrigin::BuiltIn => self.name.clone(),
            SkillOrigin::Folder { domain } | SkillOrigin::Engram { domain, .. } => {
                format!("{domain}/{}", self.name)
            }
        }
    }
}

/// `domain/<domain>`, the domain kept raw ([`ServedSkill::uri`] encodes it).
/// The fixed word means no domain name can clash with [`BUILT_IN_SKILL_PREFIX`].
pub fn skill_prefix_for_domain(domain: &str) -> String {
    format!("{DOMAIN_WORD}/{domain}")
}

/// The pre-0.38 form `skill://<name>/SKILL.md`, answered as an alias for
/// built-ins until 0.39.0.
// Remove in 0.39.0.
pub fn legacy_built_in_skill_uri(name: &str) -> String {
    format!("{SCHEME}{name}/{SKILL_MD}")
}

/// Whether `name` is a skill name this server serves: lowercase ASCII
/// letters and digits in runs joined by single hyphens, at most 64
/// characters. Stricter than the protocol's own rule, so every name accepted
/// here is accepted there.
pub fn is_valid_skill_name(name: &str) -> bool {
    name.len() <= 64
        && !name.is_empty()
        && name.split('-').all(|run| {
            !run.is_empty()
                && run
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Parse a `skill://` file URI into (prefix, name, file path); the prefix is
/// `builtin` or `domain/<d>` with `<d>` decoded. `None` for the legacy alias,
/// any other first segment and any malformed URI.
pub fn parse_skill_uri(uri: &str) -> Option<(String, String, String)> {
    let (prefix, name, rest) = parse_parts(uri)?;
    if rest.is_empty() {
        return None;
    }
    Some((prefix, name, rest.join("/")))
}

/// Parse a `skill://` directory URI into (prefix, name, dir path), the dir
/// path `""` for the skill's root. A trailing `/` is ignored.
pub fn parse_skill_dir_uri(uri: &str) -> Option<(String, String, String)> {
    let trimmed = uri.strip_suffix('/').unwrap_or(uri);
    let (prefix, name, rest) = parse_parts(trimmed)?;
    Some((prefix, name, rest.join("/")))
}

/// Split a `skill://` URI into its decoded prefix, name and remaining
/// segments, refusing anything malformed.
fn parse_parts(uri: &str) -> Option<(String, String, Vec<String>)> {
    let path = uri.strip_prefix(SCHEME)?;
    if path.contains(['?', '#']) {
        return None;
    }
    let segments: Vec<String> = path
        .split('/')
        .map(decode)
        .collect::<Option<Vec<String>>>()?;
    let (prefix, rest) = match segments.first()?.as_str() {
        BUILT_IN_SKILL_PREFIX => (BUILT_IN_SKILL_PREFIX.to_string(), &segments[1..]),
        DOMAIN_WORD => (skill_prefix_for_domain(segments.get(1)?), &segments[2..]),
        _ => return None,
    };
    // A decoded separator inside the domain, the name or a file segment
    // would read as a different path than the one the URI shows.
    if segments[1..].iter().any(|s| s.contains(['/', '\\'])) {
        return None;
    }
    let (name, rest) = rest.split_first()?;
    Some((prefix, name.clone(), rest.to_vec()))
}

/// Percent-decode one segment; `None` when it is not UTF-8, empty, `.`,
/// `..` or holds a control character.
fn decode(segment: &str) -> Option<String> {
    let decoded = percent_decode_str(segment).decode_utf8().ok()?.into_owned();
    if decoded.is_empty()
        || decoded == "."
        || decoded == ".."
        || decoded.chars().any(char::is_control)
    {
        return None;
    }
    Some(decoded)
}

fn encode(segment: &str) -> String {
    utf8_percent_encode(segment, SEGMENT).to_string()
}

/// The frontmatter of a `SKILL.md` as JSON, or `None` when it has none, it
/// is not a mapping, or `name` or `description` is not a non-empty string.
/// Keys come out sorted.
pub fn skill_frontmatter(skill_md: &str) -> Option<Map<String, Value>> {
    let parts = split_frontmatter(skill_md)?;
    let Value::Object(map) = serde_yaml_ng::from_str::<Value>(parts.yaml).ok()? else {
        return None;
    };
    let filled = |key: &str| {
        map.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    (filled("name") && filled("description")).then_some(map)
}

/// The mime type a skill file is served under: `text/markdown` for a UTF-8
/// `.md` file, else the attachment table's, else `text/plain` for UTF-8 bytes and
/// `application/octet-stream` for anything else.
pub fn skill_file_mime(path: &str, bytes: &[u8]) -> &'static str {
    if path.to_lowercase().ends_with(".md") && std::str::from_utf8(bytes).is_ok() {
        return "text/markdown";
    }
    if let Some(mime) = attachment_mime(path) {
        return mime;
    }
    if std::str::from_utf8(bytes).is_ok() {
        "text/plain"
    } else {
        "application/octet-stream"
    }
}

/// Every built-in skill in [`SKILL_ASSETS`] order, without the consolidated
/// Claude Desktop skill, each one `SKILL.md` byte for byte as it ships.
pub fn built_in_skills() -> Vec<ServedSkill> {
    SKILL_ASSETS
        .iter()
        .filter(|asset| asset.name != CONSOLIDATED)
        .map(|asset| ServedSkill {
            prefix: BUILT_IN_SKILL_PREFIX.to_string(),
            name: asset.name.to_string(),
            description: asset.description().to_string(),
            origin: SkillOrigin::BuiltIn,
            files: vec![SkillFile {
                path: SKILL_MD.to_string(),
                bytes: asset.content.as_bytes().to_vec(),
                sha256: None,
            }],
        })
        .collect()
}

/// How far a domain's provisioning decision reaches before any skill
/// folder is read. Serving and doctor's count both ask [`skill_reach`], so
/// they read the same folders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillReach {
    /// Undecided or denied, or a pick that names no valid skill: no skill,
    /// so the folder is not read.
    Nothing,
    /// A pick (`only`): at most the skills it names, so only those folders
    /// are read. Sorted, each name once.
    Names(Vec<String>),
    /// Everything but the exceptions: the whole folder is read, and
    /// [`Provision::selects`] decides per skill.
    Everything,
}

/// What `decision`, the one in force
/// ([`crate::provision::EffectiveDecision::decision`]), can serve, decided
/// from the decision alone, so no folder
/// the decision could not serve from is read. A pick keeps only its
/// `skills/<name>` keys with a valid skill name.
pub fn skill_reach(decision: Option<&Provision>) -> SkillReach {
    match decision {
        None | Some(Provision::Deny) => SkillReach::Nothing,
        Some(Provision::All { .. }) => SkillReach::Everything,
        Some(Provision::Only(keys)) => {
            let mut names: Vec<String> = keys
                .iter()
                .filter_map(|key| {
                    key.strip_prefix(ArtifactType::Skills.id())?
                        .strip_prefix('/')
                })
                .filter(|name| is_valid_skill_name(name))
                .map(str::to_string)
                .collect();
            names.sort();
            names.dedup();
            if names.is_empty() {
                SkillReach::Nothing
            } else {
                SkillReach::Names(names)
            }
        }
    }
}

/// The skills a domain's `skills` folder serves, sorted by name, plus a
/// notice for every skill left out. The file set is the provisioning scan's
/// (no hidden files, no symlinks, no unsafe path components), each file read
/// once; a skill is skipped when its folder name is not a valid skill name,
/// its `SKILL.md` is not UTF-8 or has no usable frontmatter, the frontmatter
/// `name` differs from the folder, or it exceeds [`SKILL_FILE_LIMIT`] or
/// [`SKILL_BYTE_LIMIT`]. A domain without a `skills` declaration serves none.
///
/// Every declared root is read, wherever it lies: this is what the machine
/// owner is served. A server answering anybody else keeps only the roots
/// [`contained_skills_root`] accepts and reads them with
/// [`folder_skills_in`].
pub fn folder_skills(domain: &str, entry: &DomainEntry) -> (Vec<ServedSkill>, Vec<String>) {
    folder_skills_in(domain, &skills_roots(domain, entry), None)
}

/// The skills roots `domain`'s MANIFEST declares, resolved as the
/// provisioning scan resolves them ([`resolve_source_roots`]), in
/// declaration order. A root may lie outside the domain's folder.
pub fn skills_roots(domain: &str, entry: &DomainEntry) -> Vec<PathBuf> {
    resolve_source_roots(domain, entry)
        .into_iter()
        .filter(|(kind, _)| *kind == ArtifactType::Skills)
        .map(|(_, root)| root)
        .collect()
}

/// Whether the skills `root` lies inside the domain that declares it: see
/// [`contained_skills_root`].
pub fn skills_root_inside_domain(domain: &str, entry: &DomainEntry, root: &Path) -> bool {
    contained_skills_root(domain, entry, root).is_some()
}

/// The canonical path of the skills `root` when it lies inside the domain
/// that declares it: once both are canonicalized (symlinks followed, `..`
/// resolved), `root` is the domain's own folder or below it, or below the
/// artifact mirror of the domain's origin (`<origin state dir>/artifacts`),
/// which is where a climbing declaration of a domain with an origin
/// resolves. `None` for a root outside, and for one that does not exist or
/// cannot be canonicalized. Read the returned path, not `root`, so the path
/// checked is the path read.
///
/// A root outside reaches into a folder the domain's readers were never
/// given (another domain, or any folder near the server), so it is served to
/// nobody but the machine owner.
pub fn contained_skills_root(domain: &str, entry: &DomainEntry, root: &Path) -> Option<PathBuf> {
    let root = std::fs::canonicalize(root).ok()?;
    let mut bases = Vec::new();
    if let Some(dir) = entry.file_path() {
        bases.push(dir);
    }
    if entry.origin.is_some()
        && let Ok(dir) = crate::config::origin_state_dir(domain)
    {
        bases.push(dir.join("artifacts"));
    }
    bases
        .iter()
        .filter_map(|base| std::fs::canonicalize(base).ok())
        .any(|base| root.starts_with(base))
        .then_some(root)
}

/// The folder skills under `roots`, sorted by name, plus a notice for every
/// skill left out, under the rules of [`folder_skills`]. With `only`, just
/// the skill folders it names exactly are looked at, in every root; nothing
/// else in a root is read. Each root is scanned on its own, so two roots
/// that ship the same name never merge into one skill: the first root that
/// serves it wins and a later one is skipped with a notice.
pub fn folder_skills_in(
    domain: &str,
    roots: &[PathBuf],
    only: Option<&[String]>,
) -> (Vec<ServedSkill>, Vec<String>) {
    match folder_skills_in_as(domain, roots, only, FolderBytes::All, &mut Vec::new()) {
        Ok(read) => read,
        // A read of every file never refuses on a read error: an unreadable
        // file is left out of its skill.
        Err(e) => (Vec::new(), vec![e]),
    }
}

/// A folder skill as [`folder_skill_heads_in`] lists it: no file, only what
/// a provisioning decision weighs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderSkillHead {
    pub name: String,
    /// Frontmatter `metadata.provision` is `optional`, read as
    /// [`ServedSkill::is_optional`] reads it.
    pub optional: bool,
}

impl FolderSkillHead {
    /// `skills/<name>`, as [`ServedSkill::provision_key`].
    pub fn provision_key(&self) -> String {
        format!("{}/{}", ArtifactType::Skills.id(), self.name)
    }
}

/// The names and marks of the folder skills under `roots` that
/// [`folder_skills_in`] serves: the same folders, the same checks (the name,
/// the limits on the sizes on disk, the frontmatter), but no file of a skill
/// is read except its `SKILL.md`. For a caller that needs only the names and
/// the marks, such as the new-skill notice at session start. A skill whose
/// other files change between this listing and a serving read may still be
/// left out there.
///
/// Unlike serving, a read error fails the whole listing: a root that exists
/// but cannot be read, a skill folder that cannot be listed, or a
/// `SKILL.md` that cannot be read. A skill the rules refuse is left out, as
/// serving leaves it out.
pub fn folder_skill_heads_in(
    domain: &str,
    roots: &[PathBuf],
) -> Result<Vec<FolderSkillHead>, String> {
    let (skills, _) = folder_skills_in_as(
        domain,
        roots,
        None,
        FolderBytes::SkillMdOnly,
        &mut Vec::new(),
    )?;
    Ok(skills
        .iter()
        .map(|skill| FolderSkillHead {
            name: skill.name.clone(),
            optional: skill.is_optional(),
        })
        .collect())
}

/// [`folder_skill_heads_in`] for a count that skips what it cannot read, as
/// serving skips it: a skill whose `SKILL.md` cannot be read, or a skills
/// root that cannot be listed, is left out and named in the second list
/// (the skill name, or the root's path) instead of failing the listing.
/// With `only`, just the skill folders it names are looked at, as in
/// [`folder_skills_in`].
pub fn folder_skill_heads_skipping(
    domain: &str,
    roots: &[PathBuf],
    only: Option<&[String]>,
) -> (Vec<FolderSkillHead>, Vec<String>) {
    let mut unreadable = Vec::new();
    let skills = folder_skills_in_as(
        domain,
        roots,
        only,
        FolderBytes::SkillMdSkipping,
        &mut unreadable,
    )
    .map(|(skills, _)| skills)
    .unwrap_or_default();
    let heads = skills
        .iter()
        .map(|skill| FolderSkillHead {
            name: skill.name.clone(),
            optional: skill.is_optional(),
        })
        .collect();
    (heads, unreadable)
}

/// [`folder_skills_in`] reading `bytes`. With [`FolderBytes::SkillMdOnly`]
/// a root that exists but cannot be listed, a skill folder that cannot be
/// listed, or a `SKILL.md` that cannot be read, is an error; with
/// [`FolderBytes::All`] nothing is. With [`FolderBytes::SkillMdSkipping`] a
/// root that cannot be listed and a skill whose `SKILL.md` cannot be read
/// are pushed to `unreadable` (the root's path, the skill name) and skipped.
fn folder_skills_in_as(
    domain: &str,
    roots: &[PathBuf],
    only: Option<&[String]>,
    bytes: FolderBytes,
    unreadable: &mut Vec<String>,
) -> Result<(Vec<ServedSkill>, Vec<String>), String> {
    let mut skills: BTreeMap<String, ServedSkill> = BTreeMap::new();
    let mut notices = Vec::new();
    for root in roots {
        if bytes == FolderBytes::SkillMdSkipping
            && let Err(e) = std::fs::read_dir(root)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            unreadable.push(root.display().to_string());
            continue;
        }
        if bytes == FolderBytes::SkillMdOnly
            && let Err(e) = std::fs::read_dir(root)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!(
                "domain `{domain}`: the skills folder {} cannot be read ({e})",
                root.display()
            ));
        }
        if bytes == FolderBytes::SkillMdOnly {
            skill_folders_readable(domain, root, only)?;
        }
        for (folder, files) in skill_folders(root, only, &mut notices) {
            if skills.contains_key(&folder) {
                notices.push(format!(
                    "domain `{domain}`: skill folder `{folder}` is already served from an earlier skills folder - skipping it"
                ));
                continue;
            }
            match read_folder_skill(domain, &folder, &files, bytes) {
                Ok(skill) => {
                    skills.insert(folder, skill);
                }
                Err(FolderRefusal::Invalid(reason)) => notices.push(format!(
                    "domain `{domain}`: skill folder `{folder}` {reason} - not serving it"
                )),
                Err(FolderRefusal::Unreadable(_)) if bytes == FolderBytes::SkillMdSkipping => {
                    unreadable.push(folder);
                }
                Err(FolderRefusal::Unreadable(reason)) => {
                    return Err(format!(
                        "domain `{domain}`: skill folder `{folder}` {reason}"
                    ));
                }
            }
        }
    }
    Ok((skills.into_values().collect(), notices))
}

/// For a listing that must be whole ([`FolderBytes::SkillMdOnly`]): an
/// error when a folder under `root` with a valid skill name cannot be listed
/// or its `SKILL.md` cannot be looked at. Any other folder is passed over,
/// as serving passes over it. [`skill_folders`] passes over such a
/// folder as if it held no skill, which a listing of what was seen would
/// record as absent. A root that cannot be listed is the caller's check.
fn skill_folders_readable(
    domain: &str,
    root: &Path,
    only: Option<&[String]>,
) -> Result<(), String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Ok(());
    };
    let unreadable =
        |what: &str, e: std::io::Error| format!("domain `{domain}`: {what} cannot be read ({e})");
    for entry in entries {
        let entry =
            entry.map_err(|e| unreadable(&format!("the skills folder {}", root.display()), e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || only.is_some_and(|only| !only.contains(&name)) {
            continue;
        }
        // A name serving never takes as a skill (a valid skill name is also
        // a plain path component) is passed over however it reads. A valid
        // name stays checked: a folder that cannot be looked into may hold a
        // `SKILL.md`.
        if !is_valid_skill_name(&name) {
            continue;
        }
        let folder = format!("skill folder `{name}`");
        let file_type = entry.file_type().map_err(|e| unreadable(&folder, e))?;
        if !file_type.is_dir() {
            continue;
        }
        std::fs::read_dir(entry.path()).map_err(|e| unreadable(&folder, e))?;
        match std::fs::metadata(entry.path().join(SKILL_MD)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(unreadable(&folder, e));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Which files of a skill folder [`read_folder_skill`] reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderBytes {
    /// Every file, as serving needs them.
    All,
    /// Only `SKILL.md`, enough for the name, the description and the mark.
    SkillMdOnly,
    /// Only `SKILL.md`, but a skill whose `SKILL.md` cannot be read is
    /// skipped and named instead of failing the listing, as serving skips
    /// it.
    SkillMdSkipping,
}

impl FolderBytes {
    /// Whether only `SKILL.md` is read.
    fn skill_md_only(self) -> bool {
        matches!(
            self,
            FolderBytes::SkillMdOnly | FolderBytes::SkillMdSkipping
        )
    }
}

/// Why [`read_folder_skill`] gives no skill.
enum FolderRefusal {
    /// The rules leave the skill out (the reason, for a notice).
    Invalid(String),
    /// A `SKILL.md`-only read could not read the `SKILL.md`.
    Unreadable(String),
}

impl From<String> for FolderRefusal {
    fn from(reason: String) -> Self {
        FolderRefusal::Invalid(reason)
    }
}

/// Why a skill of `files` files and `bytes` bytes is over
/// [`SKILL_FILE_LIMIT`] or [`SKILL_BYTE_LIMIT`], or `None` when it is
/// within both. The file count is checked first. The one place the limit
/// rule lives: folder skills, skill engrams and uploads into a skill folder
/// all ask here.
pub fn over_skill_limits(files: usize, bytes: u64) -> Option<String> {
    if files > SKILL_FILE_LIMIT {
        return Some(format!(
            "has {files} files, more than the {SKILL_FILE_LIMIT} files a skill may carry"
        ));
    }
    if bytes > SKILL_BYTE_LIMIT {
        return Some(format!(
            "holds more than the 16 MiB ({SKILL_BYTE_LIMIT} bytes) a skill may carry"
        ));
    }
    None
}

/// One skill folder as a [`ServedSkill`], or why it is not served. The
/// sizes on disk are checked against [`SKILL_BYTE_LIMIT`] before any file is
/// read, and the bytes read are checked again. A file that cannot be read is
/// left out, as the provisioning scan leaves it out. With
/// [`FolderBytes::SkillMdOnly`] every check runs but only `SKILL.md` is read.
fn read_folder_skill(
    domain: &str,
    folder: &str,
    files: &[(String, PathBuf)],
    bytes_read: FolderBytes,
) -> Result<ServedSkill, FolderRefusal> {
    if !is_valid_skill_name(folder) {
        return Err(
            "is not a valid skill name (lowercase letters and digits joined by single hyphens, at most 64 characters)"
                .to_string()
                .into(),
        );
    }
    // The file count first, so a folder with too many files is refused
    // before any file is looked at.
    if let Some(reason) = over_skill_limits(files.len(), 0) {
        return Err(reason.into());
    }
    let on_disk: u64 = files
        .iter()
        .filter_map(|(_, source)| std::fs::metadata(source).ok())
        .map(|meta| meta.len())
        .sum();
    if let Some(reason) = over_skill_limits(files.len(), on_disk) {
        return Err(reason.into());
    }
    let mut served = Vec::with_capacity(files.len());
    let mut total: u64 = 0;
    for (path, source) in files {
        if bytes_read.skill_md_only() && path != SKILL_MD {
            continue;
        }
        let bytes = match std::fs::read(source) {
            Ok(bytes) => bytes,
            // The head is read for a listing that must be whole.
            Err(e) if bytes_read.skill_md_only() => {
                return Err(FolderRefusal::Unreadable(format!(
                    "has a `SKILL.md` that cannot be read ({e})"
                )));
            }
            Err(_) => continue,
        };
        total += bytes.len() as u64;
        if let Some(reason) = over_skill_limits(files.len(), total) {
            return Err(reason.into());
        }
        served.push(SkillFile {
            path: path.clone(),
            bytes,
            sha256: None,
        });
    }
    let index = served
        .iter()
        .position(|f| f.path == SKILL_MD)
        .ok_or_else(|| FolderRefusal::from("has no `SKILL.md`".to_string()))?;
    let skill_md = served.remove(index);
    let text = std::str::from_utf8(&skill_md.bytes)
        .map_err(|_| FolderRefusal::from("has a `SKILL.md` that is not UTF-8 text".to_string()))?;
    let frontmatter = skill_frontmatter(text).ok_or_else(|| {
        FolderRefusal::from(
            "has a `SKILL.md` without frontmatter carrying a `name` and a `description`"
                .to_string(),
        )
    })?;
    let name = frontmatter
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if name != folder {
        return Err(FolderRefusal::from(format!(
            "has a `SKILL.md` named `{name}`, which differs from the folder name"
        )));
    }
    let description = frontmatter
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    served.insert(0, skill_md);
    Ok(ServedSkill {
        prefix: skill_prefix_for_domain(domain),
        name: folder.to_string(),
        description,
        origin: SkillOrigin::Folder {
            domain: domain.to_string(),
        },
        files: served,
    })
}

/// sha256 over every skill's [`ServedSkill::uri`] and each file's
/// [`ServedSkill::file_uri`] plus its digest, in list order, as
/// `sha256:<hex>`. Moves whenever a byte, a file or a skill moves.
pub fn skills_fingerprint(skills: &[ServedSkill]) -> String {
    let mut input = String::new();
    for skill in skills {
        input.push_str(&skill.uri());
        input.push('\n');
        for file in &skill.files {
            input.push_str(&skill.file_uri(&file.path));
            input.push('\n');
            input.push_str(&file.digest());
            input.push('\n');
        }
    }
    format!("sha256:{}", sha256_hex(input.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decision_decides_what_is_read_before_any_folder_is_opened() {
        assert_eq!(skill_reach(None), SkillReach::Nothing);
        assert_eq!(skill_reach(Some(&Provision::Deny)), SkillReach::Nothing);
        assert_eq!(skill_reach(Some(&Provision::all())), SkillReach::Everything);
        let except = Provision::All {
            except: vec!["skills/a".into()],
            also: vec![],
        };
        assert_eq!(skill_reach(Some(&except)), SkillReach::Everything);
        let pick = Provision::Only(vec![
            "skills/zeta".into(),
            "commands/deploy".into(),
            "skills/alpha".into(),
            "skills/zeta".into(),
            "skills/../x".into(),
        ]);
        assert_eq!(
            skill_reach(Some(&pick)),
            SkillReach::Names(vec!["alpha".into(), "zeta".into()])
        );
        let no_skills = Provision::Only(vec!["commands/deploy".into()]);
        assert_eq!(skill_reach(Some(&no_skills)), SkillReach::Nothing);
    }
    use crate::SKILL_ASSETS;
    use crate::config::{DomainEntry, Provision};
    use std::path::Path;

    const MANIFEST_HEAD: &str = "---\ntype: manifest\ntitle: eng\npermalink: manifest\n---\n\n\
         # eng\n\n## Scope\n\n- Engineering\n\n## When to Use\n\n- When building\n\n";

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn domain_with_skills(dir: &Path) -> DomainEntry {
        write(
            &dir.join("MANIFEST.md"),
            format!("{MANIFEST_HEAD}## Provisioning\n\n- skills: skills\n").as_bytes(),
        );
        DomainEntry::file(dir)
    }

    fn skill_md(name: &str) -> String {
        format!("---\nname: {name}\ndescription: Reads {name}\n---\n\n# {name}\n")
    }

    #[test]
    fn built_ins_keep_the_shipped_order_without_the_consolidated_skill() {
        let skills = built_in_skills();
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        let shipped: Vec<&str> = SKILL_ASSETS
            .iter()
            .map(|a| a.name)
            .filter(|n| *n != "crystalline-intelligence")
            .collect();
        assert_eq!(names, shipped);
        for s in &skills {
            assert!(is_valid_skill_name(&s.name));
            assert_eq!(s.files.len(), 1);
            assert_eq!(s.files[0].path, "SKILL.md");
            assert_eq!(
                s.files[0].bytes,
                crate::skill(&s.name).unwrap().content.as_bytes()
            );
            assert_eq!(s.uri(), format!("skill://builtin/{}/SKILL.md", s.name));
            assert_eq!(s.frontmatter()["name"], serde_json::json!(s.name));
            assert_eq!(s.version().as_deref(), Some(crate::VERSION));
            assert_eq!(s.provision_key(), format!("skills/{}", s.name));
            assert_eq!(s.qualified_name(), s.name);
            assert_eq!(s.origin, SkillOrigin::BuiltIn);
            assert_eq!(s.description, crate::skill(&s.name).unwrap().description());
        }
    }

    #[test]
    fn prefixes_use_fixed_words_so_no_domain_name_clashes() {
        assert_eq!(BUILT_IN_SKILL_PREFIX, "builtin");
        assert_eq!(skill_prefix_for_domain("builtin"), "domain/builtin");
        assert_eq!(skill_prefix_for_domain("crystalline"), "domain/crystalline");
        assert_eq!(
            legacy_built_in_skill_uri("crystalline-routing"),
            "skill://crystalline-routing/SKILL.md"
        );
        assert_eq!(
            parse_skill_uri("skill://builtin/crystalline-routing/SKILL.md"),
            Some((
                "builtin".into(),
                "crystalline-routing".into(),
                "SKILL.md".into()
            ))
        );
        assert_eq!(
            parse_skill_uri("skill://domain/builtin/x/SKILL.md"),
            Some(("domain/builtin".into(), "x".into(), "SKILL.md".into()))
        );
    }

    #[test]
    fn uris_round_trip_names_that_need_encoding() {
        // A domain with a dot, a Unicode letter and a space; a file with a space.
        let s = ServedSkill {
            prefix: skill_prefix_for_domain("team.ä x"),
            name: "tide-tables".into(),
            description: "d".into(),
            origin: SkillOrigin::Folder {
                domain: "team.ä x".into(),
            },
            files: vec![SkillFile {
                path: "SKILL.md".into(),
                bytes: skill_md("tide-tables").into_bytes(),
                sha256: None,
            }],
        };
        let uri = s.file_uri("refs/high water.md");
        assert!(uri.is_ascii() && !uri.contains(' ') && uri.starts_with("skill://domain/"));
        assert_eq!(
            uri,
            "skill://domain/team.%C3%A4%20x/tide-tables/refs/high%20water.md"
        );
        assert_eq!(
            parse_skill_uri(&uri),
            Some((
                "domain/team.ä x".into(),
                "tide-tables".into(),
                "refs/high water.md".into()
            ))
        );
        assert_eq!(
            parse_skill_uri(&s.uri()),
            Some((
                "domain/team.ä x".into(),
                "tide-tables".into(),
                "SKILL.md".into()
            ))
        );
        assert_eq!(
            s.directory_uri(""),
            "skill://domain/team.%C3%A4%20x/tide-tables"
        );
        assert_eq!(
            parse_skill_dir_uri(&s.directory_uri("")),
            Some((
                "domain/team.ä x".into(),
                "tide-tables".into(),
                String::new()
            ))
        );
        assert_eq!(
            parse_skill_dir_uri(&s.directory_uri("scripts")),
            Some((
                "domain/team.ä x".into(),
                "tide-tables".into(),
                "scripts".into()
            ))
        );
        assert_eq!(
            parse_skill_dir_uri("skill://domain/eng/tide-tables/scripts/"),
            Some(("domain/eng".into(), "tide-tables".into(), "scripts".into()))
        );
        // A slash inside a domain name stays inside its one segment.
        assert_eq!(
            ServedSkill {
                prefix: skill_prefix_for_domain("a/b"),
                ..s.clone()
            }
            .uri(),
            "skill://domain/a%2Fb/tide-tables/SKILL.md"
        );
    }

    #[test]
    fn parse_refuses_legacy_and_malformed_uris() {
        for bad in [
            "skill://crystalline-routing/SKILL.md", // legacy: handled by the service
            "skill://domain/x/SKILL.md",            // domain prefix without a skill name
            "skill://builtin/SKILL.md",
            "skill://eng/x/SKILL.md",
            "skill://domain/eng/x/../SKILL.md",
            "skill://domain/eng/x/SKILL.md?v=1",
            "skill://domain/eng//SKILL.md",
            "skill://domain/eng/x/%FF",
            "crystalline://eng/x/SKILL.md",
            "skill://domain/eng/x/a%00b",
            "skill://domain/eng/x/%2E%2E%2FSKILL.md",
            "skill://builtin/a%2Fb/SKILL.md",
            "skill://domain/eng%2Fops/x/SKILL.md",
            "skill://domain/eng%5Cops/x/SKILL.md",
        ] {
            assert_eq!(parse_skill_uri(bad), None, "{bad}");
        }
        // A decoded separator in the domain segment is refused at parse time,
        // for a directory too.
        for bad in ["skill://domain/eng%2Fops/x", "skill://domain/eng%5Cops/x/"] {
            assert_eq!(parse_skill_dir_uri(bad), None, "{bad}");
        }
        for bad in [
            "skill://domain/eng",
            "skill://builtin",
            "skill://domain/eng/x/#top",
            "skill://domain/eng/x/./a",
        ] {
            assert_eq!(parse_skill_dir_uri(bad), None, "{bad}");
        }
    }

    #[test]
    fn skill_names_follow_the_lowercase_hyphen_rule() {
        for good in ["a", "tide-tables", "x1-2y", &"a".repeat(64)] {
            assert!(is_valid_skill_name(good), "{good}");
        }
        for bad in [
            "",
            "-a",
            "a-",
            "a--b",
            "Bad_Name",
            "A",
            "ä",
            "a b",
            &"a".repeat(65),
        ] {
            assert!(!is_valid_skill_name(bad), "{bad}");
        }
    }

    #[test]
    fn frontmatter_needs_a_name_and_a_description() {
        let map = skill_frontmatter(
            "---\nname: x\ndescription: Does x\nmetadata:\n  version: 1.2.0\n---\n\nbody\n",
        )
        .unwrap();
        assert_eq!(
            serde_json::Value::Object(map).to_string(),
            r#"{"description":"Does x","metadata":{"version":"1.2.0"},"name":"x"}"#
        );
        assert_eq!(skill_frontmatter("---\nname: x\n---\n\nbody\n"), None);
        assert_eq!(
            skill_frontmatter("---\nname: x\ndescription: ''\n---\n"),
            None
        );
        assert_eq!(skill_frontmatter("---\n- a\n---\n"), None);
        assert_eq!(skill_frontmatter("no frontmatter"), None);
    }

    #[test]
    fn mime_types_prefer_markdown_then_the_attachment_table_then_utf8() {
        assert_eq!(skill_file_mime("SKILL.md", b"x"), "text/markdown");
        assert_eq!(skill_file_mime("logo.png", b"\x89PNG"), "image/png");
        assert_eq!(skill_file_mime("scripts/chart.sh", b"echo"), "text/plain");
        assert_eq!(
            skill_file_mime("logo.bin", &[0x89, b'P', b'N', b'G', 0, 0xff]),
            "application/octet-stream"
        );
        assert_eq!(
            skill_file_mime("notes/raw.md", &[b'#', b' ', 0xff, 0xfe]),
            "application/octet-stream",
            "a .md file that is not UTF-8 goes out as a blob"
        );
    }

    #[test]
    fn folder_skills_serve_the_scanned_file_set_with_skill_md_first() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let entry = domain_with_skills(dir);
        let skill = dir.join("skills/tide-tables");
        write(
            &skill.join("SKILL.md"),
            b"---\nname: tide-tables\ndescription: Reads tide tables\nmetadata:\n  version: 1.2.0\n  provision: optional\n---\n\n# Tides\n",
        );
        write(&skill.join("README.md"), b"# Readme\n");
        write(&skill.join("scripts/chart.sh"), b"#!/bin/sh\necho chart\n");
        write(&skill.join(".hidden"), b"secret\n");
        write(&skill.join(".git/config"), b"[core]\n");

        let (skills, notices) = folder_skills("eng", &entry);
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(skills.len(), 1);
        let paths: Vec<&str> = skills[0].files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["SKILL.md", "README.md", "scripts/chart.sh"]);
        assert_eq!(
            skills[0].files[2].bytes,
            std::fs::read(skill.join("scripts/chart.sh")).unwrap()
        );
        assert!(skills[0].files.iter().all(|f| f.sha256.is_none()));
        assert_eq!(
            skills[0].origin,
            SkillOrigin::Folder {
                domain: "eng".into()
            }
        );
        assert_eq!(skills[0].prefix, "domain/eng");
        assert_eq!(skills[0].name, "tide-tables");
        assert_eq!(skills[0].description, "Reads tide tables");
        assert_eq!(skills[0].qualified_name(), "eng/tide-tables");
        assert_eq!(skills[0].version().as_deref(), Some("1.2.0"));
        assert_eq!(skills[0].file("README.md").unwrap().bytes, b"# Readme\n");
        assert!(skills[0].file(".hidden").is_none());
        // is_optional agrees with the provisioning scan's mark
        let (scanned, _) = crate::provision::scan_domain(
            "eng",
            &crate::provision::resolve_source_roots("eng", &entry),
        );
        assert!(!scanned.files.is_empty());
        assert!(skills[0].is_optional() && scanned.files.iter().all(|f| f.optional));
    }

    #[test]
    fn a_required_folder_skill_is_not_optional_and_a_number_version_reads_as_text() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = domain_with_skills(tmp.path());
        write(
            &tmp.path().join("skills/tide-tables/SKILL.md"),
            b"---\nname: tide-tables\ndescription: d\nmetadata:\n  version: 2\n---\n",
        );
        let (skills, _) = folder_skills("eng", &entry);
        let (scanned, _) = crate::provision::scan_domain(
            "eng",
            &crate::provision::resolve_source_roots("eng", &entry),
        );
        assert!(!skills[0].is_optional() && scanned.files.iter().all(|f| !f.optional));
        assert_eq!(skills[0].version().as_deref(), Some("2"));
    }

    #[cfg(unix)]
    #[test]
    fn folder_skills_leave_out_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let entry = domain_with_skills(dir);
        let skill = dir.join("skills/tide-tables");
        write(&skill.join("SKILL.md"), skill_md("tide-tables").as_bytes());
        write(&skill.join("real.sh"), b"echo real\n");
        write(&dir.join("elsewhere/secret.txt"), b"secret\n");
        std::os::unix::fs::symlink("real.sh", skill.join("link.sh")).unwrap();
        std::os::unix::fs::symlink("../../elsewhere", skill.join("linked-dir")).unwrap();

        let (skills, _) = folder_skills("eng", &entry);
        let paths: Vec<&str> = skills[0].files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["SKILL.md", "real.sh"]);
    }

    #[test]
    fn folder_skills_skips_what_rmcp_would_reject() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let entry = domain_with_skills(dir);
        let skills_dir = dir.join("skills");
        write(
            &skills_dir.join("good/SKILL.md"),
            skill_md("good").as_bytes(),
        );
        write(
            &skills_dir.join("Bad_Name/SKILL.md"),
            skill_md("Bad_Name").as_bytes(),
        );
        write(
            &skills_dir.join("mismatch/SKILL.md"),
            skill_md("other").as_bytes(),
        );
        write(
            &skills_dir.join("nodesc/SKILL.md"),
            b"---\nname: nodesc\n---\n\nbody\n",
        );
        write(&skills_dir.join("binary/SKILL.md"), &[0xff, 0xfe, 0x00]);
        write(&skills_dir.join("big/SKILL.md"), skill_md("big").as_bytes());
        for i in 0..SKILL_FILE_LIMIT {
            write(&skills_dir.join(format!("big/f{i}.txt")), b"x");
        }

        let (skills, notices) = folder_skills("eng", &entry);
        assert_eq!(
            skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["good"]
        );
        for needle in ["Bad_Name", "mismatch", "nodesc", "binary", "big"] {
            assert!(
                notices
                    .iter()
                    .any(|n| n.contains(needle) && n.contains("eng")),
                "{needle}: {notices:?}"
            );
        }

        // The MANIFEST keeps only the first `skills` declaration, so a second
        // root that ships `good` again is fed through the reader directly.
        let second = dir.join("more");
        write(&second.join("good/SKILL.md"), skill_md("good").as_bytes());
        write(&second.join("good/extra.md"), b"extra\n");
        let (skills, notices) = folder_skills_in("eng", &[skills_dir.clone(), second], None);
        let good: Vec<&ServedSkill> = skills.iter().filter(|s| s.name == "good").collect();
        assert_eq!(good.len(), 1);
        assert_eq!(good[0].files.len(), 1, "the second root never merges in");
        assert!(
            notices
                .iter()
                .any(|n| n.contains("`good`") && n.contains("already")),
            "{notices:?}"
        );
    }

    #[test]
    fn folder_skill_heads_list_what_serving_serves() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let entry = domain_with_skills(dir);
        let skills_dir = dir.join("skills");
        write(
            &skills_dir.join("good/SKILL.md"),
            skill_md("good").as_bytes(),
        );
        write(&skills_dir.join("good/notes.md"), b"notes\n");
        write(
            &skills_dir.join("picked/SKILL.md"),
            b"---\nname: picked\ndescription: Reads picked\nmetadata:\n  provision: optional\n---\n\nbody\n",
        );
        write(
            &skills_dir.join("nodesc/SKILL.md"),
            b"---\nname: nodesc\n---\n\nbody\n",
        );
        write(
            &skills_dir.join("mismatch/SKILL.md"),
            skill_md("other").as_bytes(),
        );
        write(&skills_dir.join("big/SKILL.md"), skill_md("big").as_bytes());
        for i in 0..SKILL_FILE_LIMIT {
            write(&skills_dir.join(format!("big/f{i}.txt")), b"x");
        }

        let roots = skills_roots("eng", &entry);
        let (served, _) = folder_skills_in("eng", &roots, None);
        let heads = folder_skill_heads_in("eng", &roots).unwrap();
        let served: Vec<(String, bool)> = served
            .iter()
            .map(|s| (s.name.clone(), s.is_optional()))
            .collect();
        let named: Vec<(String, bool)> =
            heads.iter().map(|h| (h.name.clone(), h.optional)).collect();
        assert_eq!(named, served);
        assert_eq!(
            named,
            [("good".to_string(), false), ("picked".to_string(), true)]
        );
        assert_eq!(heads[0].provision_key(), "skills/good");
    }

    /// The heads read no file but `SKILL.md`, and a listing that cannot be
    /// whole fails: a `SKILL.md` or a root that cannot be read.
    #[cfg(unix)]
    #[test]
    fn folder_skill_heads_read_only_skill_md_and_fail_on_a_read_error() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let tmp = tempfile::tempdir().unwrap();
        let entry = domain_with_skills(tmp.path());
        let skills_dir = tmp.path().join("skills");
        write(
            &skills_dir.join("good/SKILL.md"),
            skill_md("good").as_bytes(),
        );
        let notes = skills_dir.join("good/notes.md");
        write(&notes, b"notes\n");
        let roots = skills_roots("eng", &entry);

        // Another file of the skill is never opened.
        mode(&notes, 0o000);
        let heads = folder_skill_heads_in("eng", &roots);
        mode(&notes, 0o644);
        assert_eq!(heads.unwrap().len(), 1);

        let skill_md_path = skills_dir.join("good/SKILL.md");
        mode(&skill_md_path, 0o000);
        let unreadable_skill_md = folder_skill_heads_in("eng", &roots);
        mode(&skill_md_path, 0o644);
        let err = unreadable_skill_md.unwrap_err();
        assert!(
            err.contains("`good`") && err.contains("cannot be read"),
            "{err}"
        );

        // A folder whose name serving never takes as a skill is passed over
        // however it reads, as serving passes over it.
        for name in ["Scratch", "scratch_notes", "two--hyphens"] {
            let dir = skills_dir.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            mode(&dir, 0o000);
        }
        let with_junk = folder_skill_heads_in("eng", &roots);
        for name in ["Scratch", "scratch_notes", "two--hyphens"] {
            mode(&skills_dir.join(name), 0o755);
        }
        assert_eq!(with_junk.unwrap().len(), 1);

        // A skill folder that cannot be looked into is not a folder without
        // a skill: read as absent, it would be named as new once it reads
        // again.
        let good_dir = skills_dir.join("good");
        mode(&good_dir, 0o000);
        let unreadable_folder = folder_skill_heads_in("eng", &roots);
        mode(&good_dir, 0o755);
        let err = unreadable_folder.unwrap_err();
        assert!(
            err.contains("`good`") && err.contains("cannot be read"),
            "{err}"
        );

        mode(&skills_dir, 0o000);
        let unreadable_root = folder_skill_heads_in("eng", &roots);
        mode(&skills_dir, 0o755);
        assert!(unreadable_root.unwrap_err().contains("cannot be read"));

        // A root that is not there lists nothing, as serving skips it.
        assert_eq!(
            folder_skill_heads_in("eng", &[tmp.path().join("nowhere")]).unwrap(),
            Vec::new()
        );
    }

    #[test]
    fn folder_skills_skip_a_skill_over_the_byte_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = domain_with_skills(tmp.path());
        let skill = tmp.path().join("skills/heavy");
        write(&skill.join("SKILL.md"), skill_md("heavy").as_bytes());
        let file = std::fs::File::create(skill.join("blob.bin")).unwrap();
        file.set_len(SKILL_BYTE_LIMIT).unwrap();
        let (skills, notices) = folder_skills("eng", &entry);
        assert!(skills.is_empty());
        assert!(notices.iter().any(|n| n.contains("heavy")), "{notices:?}");
    }

    #[test]
    fn a_domain_without_provisioning_serves_no_folder_skills() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("MANIFEST.md"), MANIFEST_HEAD.as_bytes());
        write(
            &tmp.path().join("skills/good/SKILL.md"),
            skill_md("good").as_bytes(),
        );
        let entry_without_provisioning = DomainEntry::file(tmp.path());
        let (skills, notices) = folder_skills("eng", &entry_without_provisioning);
        assert!(skills.is_empty() && notices.is_empty());
    }

    #[test]
    fn the_committed_fixture_serves_its_bytes_unchanged() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/served-skill");
        let (skills, notices) = folder_skills("fixture", &DomainEntry::file(&dir));
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(skills.len(), 1);
        let s = &skills[0];
        assert_eq!(s.version().as_deref(), Some("1.2.0"));
        assert_eq!(s.file("refs/crlf.md").unwrap().bytes, b"a\r\nb\r\n");
        assert_eq!(
            s.file("logo.bin").unwrap().bytes,
            [0x89, b'P', b'N', b'G', 0, 0xff]
        );
        assert!(s.file("scripts/chart.sh").is_some());
    }

    #[test]
    fn a_skills_root_counts_as_inside_only_when_it_canonicalizes_into_the_domain() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("eng");
        let entry = domain_with_skills(&dir);
        write(&dir.join("skills/a/SKILL.md"), skill_md("a").as_bytes());
        write(
            &tmp.path().join("other/skills/b/SKILL.md"),
            skill_md("b").as_bytes(),
        );
        let roots = skills_roots("eng", &entry);
        assert_eq!(roots, [dir.join("skills")]);
        assert!(skills_root_inside_domain("eng", &entry, &roots[0]));
        // Climbing out, even through the domain's own folder name.
        for outside in ["../other/skills", "../eng/../other/skills"] {
            assert!(
                !skills_root_inside_domain("eng", &entry, &dir.join(outside)),
                "{outside}"
            );
        }
        // A root that does not exist is not inside anything.
        assert!(!skills_root_inside_domain(
            "eng",
            &entry,
            &dir.join("missing")
        ));
        #[cfg(unix)]
        {
            let linked = tmp.path().join("linked");
            let entry = domain_with_skills(&linked);
            std::os::unix::fs::symlink("../other/skills", linked.join("skills")).unwrap();
            let roots = skills_roots("linked", &entry);
            assert!(!skills_root_inside_domain("linked", &entry, &roots[0]));
        }
    }

    #[test]
    fn a_named_read_looks_only_at_the_folders_it_names() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = domain_with_skills(tmp.path());
        let skills_dir = tmp.path().join("skills");
        write(
            &skills_dir.join("good/SKILL.md"),
            skill_md("good").as_bytes(),
        );
        write(
            &skills_dir.join("other/SKILL.md"),
            skill_md("other").as_bytes(),
        );
        write(&skills_dir.join("broken/SKILL.md"), &[0xff, 0xfe]);
        let roots = skills_roots("eng", &entry);
        let (skills, notices) = folder_skills_in("eng", &roots, Some(&["good".to_string()]));
        assert_eq!(
            skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["good"]
        );
        assert!(notices.is_empty(), "{notices:?}");
        let (all, notices) = folder_skills_in("eng", &roots, None);
        assert_eq!(all.len(), 2);
        assert!(notices.iter().any(|n| n.contains("broken")), "{notices:?}");
    }

    #[test]
    fn the_skill_limits_are_512_files_and_16_mib() {
        assert_eq!(over_skill_limits(512, 16 * 1024 * 1024), None);
        let files = over_skill_limits(513, 0).expect("over the file limit");
        assert!(files.contains("512 files"), "{files}");
        let bytes = over_skill_limits(1, 16 * 1024 * 1024 + 1).expect("over the byte limit");
        assert!(bytes.contains(&SKILL_BYTE_LIMIT.to_string()), "{bytes}");
        assert!(bytes.contains("16 MiB"), "{bytes}");
    }

    #[test]
    fn the_fingerprint_moves_with_a_byte_and_not_without() {
        let a = built_in_skills();
        assert_eq!(
            skills_fingerprint(&a),
            skills_fingerprint(&built_in_skills())
        );
        let mut b = a.clone();
        b[0].files[0].bytes.push(b'\n');
        assert_ne!(skills_fingerprint(&a), skills_fingerprint(&b));
        assert!(skills_fingerprint(&a).starts_with("sha256:"));
        // A known digest stands in for the bytes.
        let mut c = a.clone();
        c[0].files[0].sha256 = Some("sha256:00".into());
        assert_ne!(skills_fingerprint(&a), skills_fingerprint(&c));
    }
}

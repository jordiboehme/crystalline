//! Provisioning from connected domains (0.39.0): the cached bundle of what a
//! connected server admits for one mounted domain, and the domain entries a
//! local reconcile installs from.
//!
//! The server keeps the person's decision on their account and answers
//! `provision_bundle` with the artifacts that decision admits: each file
//! with its kind, its path inside that kind, its sha256 and its bytes. This
//! machine checks every file against its digest and its path against the
//! root before anything is written, writes the whole bundle into a fresh
//! folder and swaps it in, so the cache is always one whole answer. A
//! reconcile reads the cache only, checks every file again and installs
//! from it as from a local domain's folders, through the same installer and
//! with the same receipts.
//!
//! The offline rule: a fetch that fails or times out never touches the
//! cache, and a mounted domain whose cache cannot be used is held: the
//! reconcile keeps what it installed ([`ConnectedProvision::held`]). Only a
//! successful answer without an artifact, a changed decision, or a
//! disconnect removes something.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use crystalline_core::config::{DomainEntry, Provision};
use crystalline_core::time::{self, Stamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::server_client::{Budget, CtlAnswer, RemoteFailure};
use crate::source_set::SourceSet;
use crate::sources::SourceRecord;

/// The ctl command a connected machine fetches one domain's bundle with.
pub const BUNDLE_COMMAND: &str = "provision_bundle";

/// The largest bundle answer, on both ends: the server refuses to build a
/// larger one and this client reads no more than this (plus
/// [`BUNDLE_ENVELOPE`]). The same ceiling as an MCP tool body.
pub const BUNDLE_CAP: usize = 15 * 1024 * 1024;

/// Room for the envelope around a bundle of [`BUNDLE_CAP`].
pub const BUNDLE_ENVELOPE: usize = 64 * 1024;

/// The folder in a source's host folder that holds one folder per mounted
/// domain, by the server's name for it.
pub const PROVISION_DIR: &str = "provision";

/// The sentence of a source's last failed bundle fetch, in its
/// [`PROVISION_DIR`]: kept until a fetch succeeds, so what reads the cache
/// alone (the skills index) can say the cache may be out of date.
pub const BUNDLE_FAILURE_FILE: &str = ".last-failure";

/// The description of a cached bundle, beside its kind folders.
const META_FILE: &str = "bundle.json";

/// The artifact kinds a bundle may carry, as their folder names.
const KINDS: [&str; 4] = ["skills", "commands", "agents", "mcps"];

/// One file of a bundle, without its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleFile {
    /// Its kind folder: `skills`, `commands`, `agents` or `mcps`.
    pub kind: String,
    /// Its path inside the kind folder, `/`-separated.
    pub path: String,
    /// Lowercase hex sha256 of its bytes.
    pub sha256: String,
    /// Whether it is installed executable.
    #[serde(default)]
    pub executable: bool,
}

/// What a cached bundle holds, as the server answered it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleMeta {
    /// The account it was answered for.
    pub account: String,
    /// Its etag.
    pub etag: String,
    /// When the server last confirmed it.
    #[serde(with = "time::serde::stamp")]
    pub fetched_at: Stamp,
    /// The keys of the artifacts the decision admits (`skills/<name>`,
    /// `commands/<name>`), the optional ones taken among them.
    pub keys: Vec<String>,
    /// Every file.
    pub files: Vec<BundleFile>,
    /// Whether the server's MANIFEST default admits them (the account
    /// decided nothing there). Absent in a cache from before, which reads
    /// as a decision.
    #[serde(default)]
    pub default: bool,
}

/// The cached bundle folder of the domain `remote` in `host_dir`.
pub fn bundle_dir(host_dir: &Path, remote: &str) -> PathBuf {
    host_dir.join(PROVISION_DIR).join(remote)
}

/// Whether `path` is a relative path that stays inside the folder it is
/// joined to: not empty, not absolute, no `.` or `..` component, no empty
/// component, and none of `\`, `:` or a NUL byte (a Windows drive or
/// separator).
pub fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(['\\', ':', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Why a bundle answer was not cached.
fn refused(remote: &str, why: impl std::fmt::Display) -> String {
    format!("the provisioning bundle of '{remote}' was not used: {why}")
}

/// The MANIFEST of a cached bundle: the four kind folders declared, so a
/// reconcile reads the cache as a local domain's folders.
fn manifest(remote: &str, by_default: bool) -> String {
    // The server's default travels as the same MANIFEST key a local domain
    // sets, so a reconcile reads it as a default and says so once.
    let default = if by_default {
        "provisioning: allow\n"
    } else {
        ""
    };
    format!(
        "---\ntype: manifest\ntitle: {remote}\npermalink: manifest\n{default}---\n\n# {remote}\n\n\
         ## Provisioning\n\n- skills: skills\n- commands: commands\n- agents: agents\n- mcps: mcps\n"
    )
}

/// Store the bundle answer `data` for the domain `remote` in `host_dir`,
/// answered for `account` with `etag`: every file checked against its
/// sha256 and its path against the root first, the whole bundle written to
/// a fresh folder and then swapped in. On any refusal nothing is written and
/// the cache stays as it was.
pub fn store_bundle(
    host_dir: &Path,
    account: &str,
    remote: &str,
    data: &Value,
    etag: &str,
) -> Result<(), String> {
    if !crystalline_core::provision::is_plain_component(remote) {
        return Err(refused(remote, "the domain name is not a plain name"));
    }
    let keys: Vec<String> = data
        .get("keys")
        .and_then(Value::as_array)
        .map(|keys| {
            keys.iter()
                .filter_map(|k| k.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut files = Vec::new();
    let mut decoded = Vec::new();
    let mut total = 0usize;
    let mut seen = HashSet::new();
    for file in data
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = file["kind"].as_str().unwrap_or_default();
        let path = file["path"].as_str().unwrap_or_default();
        if !KINDS.contains(&kind) {
            return Err(refused(remote, format!("'{kind}' is not an artifact kind")));
        }
        if !safe_relative(path) {
            return Err(refused(
                remote,
                format!("the path '{path}' leaves the bundle's folder"),
            ));
        }
        if !seen.insert(format!("{kind}/{path}")) {
            return Err(refused(remote, format!("'{kind}/{path}' comes twice")));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(file["content"].as_str().unwrap_or_default())
            .map_err(|e| refused(remote, format!("'{kind}/{path}' is not base64: {e}")))?;
        total += bytes.len();
        if total > BUNDLE_CAP {
            return Err(refused(remote, "it is larger than the bundle limit"));
        }
        let sha256 = hex(&Sha256::digest(&bytes));
        if file["sha256"].as_str() != Some(sha256.as_str()) {
            return Err(refused(
                remote,
                format!("'{kind}/{path}' does not match its sha256"),
            ));
        }
        files.push(BundleFile {
            kind: kind.to_string(),
            path: path.to_string(),
            sha256,
            executable: file["executable"].as_bool().unwrap_or(false),
        });
        decoded.push(bytes);
    }
    let meta = BundleMeta {
        account: account.to_string(),
        etag: etag.to_string(),
        fetched_at: time::now(),
        keys,
        files,
        default: data
            .get("default")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let parent = host_dir.join(PROVISION_DIR);
    std::fs::create_dir_all(&parent).map_err(|e| refused(remote, e))?;
    let fresh = parent.join(format!(
        ".{remote}.new-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_dir_all(&fresh);
    let write = || -> std::io::Result<()> {
        std::fs::create_dir(&fresh)?;
        for (file, bytes) in meta.files.iter().zip(&decoded) {
            let path = fresh.join(&file.kind).join(&file.path);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, bytes)?;
            #[cfg(unix)]
            if file.executable {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            }
        }
        for kind in KINDS {
            std::fs::create_dir_all(fresh.join(kind))?;
        }
        std::fs::write(fresh.join("MANIFEST.md"), manifest(remote, meta.default))?;
        std::fs::write(
            fresh.join(META_FILE),
            serde_json::to_vec(&meta).map_err(std::io::Error::other)?,
        )?;
        Ok(())
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(refused(remote, e));
    }
    let target = bundle_dir(host_dir, remote);
    let old = parent.join(format!(".{remote}.old"));
    let _ = std::fs::remove_dir_all(&old);
    if target.exists() {
        std::fs::rename(&target, &old).map_err(|e| refused(remote, e))?;
    }
    if let Err(e) = std::fs::rename(&fresh, &target) {
        // Put the last good bundle back.
        let _ = std::fs::rename(&old, &target);
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(refused(remote, e));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// The cached bundle's description, when it was answered for `account`.
pub fn read_bundle_meta(host_dir: &Path, account: &str, remote: &str) -> Option<BundleMeta> {
    let bytes = std::fs::read(bundle_dir(host_dir, remote).join(META_FILE)).ok()?;
    let meta: BundleMeta = serde_json::from_slice(&bytes).ok()?;
    (meta.account == account).then_some(meta)
}

/// The cached bundle of `remote`, when every file in it is a plain file
/// (no link on the way to it) under a safe path and still matches its
/// sha256: the check before anything is installed from it.
pub fn verified_bundle(host_dir: &Path, account: &str, remote: &str) -> Option<BundleMeta> {
    let meta = read_bundle_meta(host_dir, account, remote)?;
    let root = bundle_dir(host_dir, remote);
    if !plain_dir(&root) {
        return None;
    }
    for file in &meta.files {
        if !KINDS.contains(&file.kind.as_str()) || !safe_relative(&file.path) {
            return None;
        }
        let mut at = root.join(&file.kind);
        if !plain_dir(&at) {
            return None;
        }
        let parts: Vec<&str> = file.path.split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            at = at.join(part);
            let Ok(found) = std::fs::symlink_metadata(&at) else {
                return None;
            };
            let last = i + 1 == parts.len();
            if found.file_type().is_symlink() || (last && !found.is_file()) {
                return None;
            }
        }
        let bytes = std::fs::read(&at).ok()?;
        if hex(&Sha256::digest(&bytes)) != file.sha256 {
            return None;
        }
    }
    Some(meta)
}

/// Lowercase hex of `bytes`.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `path` is a folder and no link.
fn plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// What a local reconcile installs from connected domains: one domain
/// entry per mounted domain with a verified bundle, by this machine's name,
/// and the mounted domains it must hold as installed.
#[derive(Debug, Default, Clone)]
pub struct ConnectedProvision {
    /// This machine's name and the entry of each mounted domain with a
    /// verified bundle: its cached folder, with a decision that installs
    /// everything the bundle holds.
    pub entries: Vec<(String, DomainEntry)>,
    /// The mounted domains without a usable bundle (none fetched yet, or
    /// one that failed its check): a reconcile keeps what it installed for
    /// them.
    pub held: HashSet<String>,
}

/// [`ConnectedProvision`] from the cache alone: no server is asked.
pub fn connected_provision(set: &SourceSet) -> ConnectedProvision {
    let table = set.routing_table();
    let mut out = ConnectedProvision::default();
    for record in set.records() {
        let host_dir = record.host_dir(set.remote_dir());
        for mount in table.of_source(&record.name) {
            match verified_bundle(&host_dir, &record.account, &mount.remote) {
                Some(meta) => {
                    let mut entry = DomainEntry::file(bundle_dir(&host_dir, &mount.remote));
                    // A default stays a default here (its MANIFEST says so),
                    // so its notice comes once; a decision installs
                    // everything the bundle holds.
                    entry.provision = (!meta.default).then_some(Provision::All {
                        except: Vec::new(),
                        also: meta.keys,
                    });
                    out.entries.push((mount.local.clone(), entry));
                }
                None => {
                    out.held.insert(mount.local.clone());
                }
            }
        }
    }
    out
}

/// [`connected_provision`] for a process with no source set of its own (a
/// command line run with no daemon, a session start): this machine's
/// sources from `remote_dir` and the environment, named against `config`'s
/// local domains. Empty when no source is connected.
pub fn connected_provision_for(
    remote_dir: PathBuf,
    config: &crystalline_core::config::GlobalConfig,
) -> ConnectedProvision {
    let api_url = config.github.as_ref().and_then(|g| g.api_url.clone());
    let local = config
        .domains
        .iter()
        .map(|(name, entry)| crate::mounts::LocalDomain {
            name: name.clone(),
            aliases: entry.aliases.clone(),
            origin: entry
                .origin
                .as_ref()
                .map(|origin| crate::mounts::OriginIdentity::of(origin, api_url.as_deref())),
        })
        .collect();
    let set = SourceSet::load(remote_dir, local, crystalline_core::secret_env::process_var);
    if set.is_empty() {
        return ConnectedProvision::default();
    }
    connected_provision(&set)
}

/// What [`refresh_bundles`] found.
#[derive(Debug, Default)]
pub struct BundleRefresh {
    /// Whether any cached bundle changed (or was removed).
    pub changed: bool,
    /// One sentence per source that could not be asked or answered with an
    /// error, naming it.
    pub notes: Vec<String>,
}

/// Fetch the bundle of every mounted domain from its source, with the
/// cached etag, within `deadline` per source, and cache what changed. A
/// source that cannot be reached keeps its cache whole, and one sentence
/// names it. A source that answers without a bundle for a domain this
/// machine no longer mounts has that folder removed.
pub async fn refresh_bundles(set: &Arc<SourceSet>, deadline: Duration) -> BundleRefresh {
    let table = set.routing_table();
    let mut out = BundleRefresh::default();
    let mut asked = tokio::task::JoinSet::new();
    for record in set.records() {
        let remotes: Vec<String> = table
            .of_source(&record.name)
            .map(|m| m.remote.clone())
            .collect();
        let set = set.clone();
        asked.spawn(async move {
            let host_dir = record.host_dir(set.remote_dir());
            let (changed, note) =
                refresh_source(&set, &record, &host_dir, &remotes, deadline).await;
            (changed, note)
        });
    }
    while let Some(done) = asked.join_next().await {
        if let Ok((changed, note)) = done {
            out.changed |= changed;
            out.notes.extend(note);
        }
    }
    out.notes.sort();
    out
}

/// [`refresh_bundles`] for one source.
async fn refresh_source(
    set: &SourceSet,
    record: &SourceRecord,
    host_dir: &Path,
    remotes: &[String],
    deadline: Duration,
) -> (bool, Option<String>) {
    let mut changed = false;
    let started = std::time::Instant::now();
    for remote in remotes {
        let mut request = json!({ "v": 1, "cmd": BUNDLE_COMMAND, "domain": remote });
        if let Some(meta) = read_bundle_meta(host_dir, &record.account, remote) {
            request["if_none_match"] = json!(meta.etag);
        }
        let left = deadline.saturating_sub(started.elapsed());
        match set
            .command_answer(&record.name, request, left, Budget::Own)
            .await
        {
            Ok(CtlAnswer::NotModified { .. }) => {}
            Ok(CtlAnswer::Data { data, etag }) => {
                match store_bundle(
                    host_dir,
                    &record.account,
                    remote,
                    &data,
                    &etag.unwrap_or_default(),
                ) {
                    Ok(()) => changed = true,
                    Err(why) => {
                        tracing::warn!("{}: {why}", record.name);
                        let note = format!("{}: {why}", record.name);
                        note_failure(host_dir, Some(&note));
                        return (changed, Some(note));
                    }
                }
            }
            Err(failure) => {
                let note = unreached(&record.name, &failure);
                note_failure(host_dir, Some(&note));
                return (changed, Some(note));
            }
        }
    }
    note_failure(host_dir, None);
    // A domain this machine no longer mounts leaves the cache.
    let kept: BTreeSet<&str> = remotes.iter().map(String::as_str).collect();
    if let Ok(read) = std::fs::read_dir(host_dir.join(PROVISION_DIR)) {
        for found in read.flatten() {
            let name = found.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') && !kept.contains(name.as_str()) {
                let _ = std::fs::remove_dir_all(found.path());
                changed = true;
            }
        }
    }
    (changed, None)
}

/// Keep `note` as the source's last failed fetch, or forget it.
fn note_failure(host_dir: &Path, note: Option<&str>) {
    let path = host_dir.join(PROVISION_DIR).join(BUNDLE_FAILURE_FILE);
    match note {
        Some(note) => {
            let _ = std::fs::create_dir_all(host_dir.join(PROVISION_DIR));
            let _ = std::fs::write(path, note);
        }
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// One sentence per source whose last bundle fetch failed, read from the
/// cache alone: what was installed from it may be out of date.
pub fn bundle_failures(set: &SourceSet) -> Vec<String> {
    let mut out: Vec<String> = set
        .records()
        .iter()
        .filter_map(|record| {
            std::fs::read_to_string(
                record
                    .host_dir(set.remote_dir())
                    .join(PROVISION_DIR)
                    .join(BUNDLE_FAILURE_FILE),
            )
            .ok()
        })
        .collect();
    out.sort();
    out
}

/// The sentence for a source whose bundles could not be refreshed.
pub fn unreached(source: &str, failure: &RemoteFailure) -> String {
    let missing = crate::fanout::missing_from(source, failure);
    format!(
        "{source} {}; what this machine installed from it stays as it is",
        missing.reason
    )
}

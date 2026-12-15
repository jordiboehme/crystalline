//! Provisioning: turning a domain's declared artifact folders into installed
//! skills, commands, agents and MCP configs inside an AI harness's own
//! config directory.
//!
//! `model` reads a domain's `MANIFEST.md` `## Provisioning` section into
//! resolved source roots, scans those roots into a hashed [`model::DomainArtifacts`]
//! set, and projects every domain's artifacts through one harness's support
//! matrix into a [`model::DesiredSet`] - the keys a reconcile engine (M5) will
//! diff against a harness's live directory. `receipt` is the on-disk memory
//! of what a previous reconcile installed, so a later run can tell "still
//! current", "changed upstream" and "user-edited, leave it" apart. `reconcile`
//! is the engine that finally acts on that diff: writing, updating, adopting
//! and retiring files inside a harness's config directory and registering MCP
//! servers through a runner trait. `clash` gives the copies of a skill name that
//! two domains ship a name of their own.
//!
//! `model` and `receipt` only ever read the filesystem and hash bytes;
//! `reconcile` is the one place that writes into a harness's config directory.
//! Even there, process work (registering an MCP server through a harness CLI)
//! stays behind the [`reconcile::McpRunner`] trait, so this crate keeps its
//! promise never to spawn a child or depend on an async runtime.

pub mod clash;
pub mod effective;
pub mod model;
pub mod receipt;
pub mod reconcile;
pub mod seen_skills;
pub mod select;
pub(crate) mod translate;

pub use clash::SkillNames;
pub use effective::EffectiveDecision;
pub use model::{
    ArtifactFile, ArtifactListing, ArtifactListingReport, DesiredFile, DesiredMcp, DesiredPayload,
    DesiredSet, DomainArtifacts, McpArtifact, artifact_key, desired_set, harness_supports,
    is_plain_component, list_artifacts, mcp_key, parse_artifact_key, resolve_source_roots,
    scan_domain, skill_engram_files, skill_folders,
};
pub use receipt::{
    DomainSources, HarnessState, InstalledFile, InstalledMcp, ProvisionReceipt, SourceFile,
    SourceStamp, load, plain_rel_key, receipt_path, save, sha256_hex,
};
pub use reconcile::{
    ActionStatus, ArtifactAction, DeferringMcpRunner, McpOutcome, McpRunner, reconcile_harness,
};
pub use seen_skills::{SkillSighting, SkillSightings, new_skill_notices, seen_skills_path};
pub use select::{SelectionChange, SelectionOutcome, change_selection};
pub use translate::{Agent, Command};

// --- orchestration -------------------------------------------------------
//
// Everything below is the decision layer every surface (the cli's `provision`
// commands, the MCP tool, the session-start auto-reconcile) calls through:
// [`installed_harnesses`] reads which harnesses a user has actually onboarded,
// [`apply`] scans every opted-in domain and reconciles it into those
// harnesses in one pass, [`status`] reports the same picture without writing
// anything, and [`any_domain_declares`] is the cheap check that gates a
// harness's visibility for domains that have not declared anything to
// provision at all.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::config::{self, DomainEntry, GlobalConfig, Provision};
use crate::harness::{DeliveryEvidence, HarnessKind, SkillDelivery, artifact_base};
use crate::manifest::{ArtifactType, Manifest};
use crate::parse::parse_engram;
use crate::served_skill::{ServedSkill, SkillOrigin};
use crate::time::Stamp;

// --- installed-harness gate -----------------------------------------------

/// The install receipt's fixed location, `<state_dir>/installs.json`. The cli
/// crate owns the receipt's full model (it is the one that writes it); this
/// mirrors only its path, the same way [`receipt_path`] does for the
/// provisioning receipt.
pub fn install_receipt_path() -> anyhow::Result<PathBuf> {
    Ok(config::state_dir()?.join("installs.json"))
}

/// Harnesses recorded in the install receipt at `path`. Reads the file
/// shallowly (`installs[].harness` id strings); a missing, unreadable or
/// unparseable file is an empty list, never an error. The full receipt model
/// stays in the cli crate; this reader tracks only the harness ids and
/// tolerates unknown fields so the two cannot drift apart on shape.
///
/// A user-scope and a project-scope install of the same harness are one
/// harness: provisioning targets a harness's config directory as a whole, not
/// an install scope. The result is ordered by [`HarnessKind`]'s own
/// declaration order rather than the receipt's row order, so it stays stable
/// no matter what order `install`/`uninstall` left the rows in. An id this
/// binary does not recognize (a newer harness written by a future version) is
/// skipped rather than turned into an error.
pub fn installed_harnesses(path: &Path) -> Vec<HarnessKind> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let Some(installs) = value.get("installs").and_then(|v| v.as_array()) else {
        return Vec::new();
    };

    let mut present: HashSet<&'static str> = HashSet::new();
    for install in installs {
        if let Some(id) = install.get("harness").and_then(|v| v.as_str())
            && let Some(kind) = HarnessKind::from_id(id)
        {
            present.insert(kind.id());
        }
    }

    HarnessKind::ALL
        .into_iter()
        .filter(|k| present.contains(k.id()))
        .collect()
}

/// Harnesses recorded in the install receipt at `path` whose install actually
/// wired session hooks (`installs[].parts.hooks == true`), the subset of
/// [`installed_harnesses`] that onboards itself at session start without the
/// MCP server having to. An install run with `--skip-hooks` records `hooks:
/// false` and is therefore absent here, and an uninstalled target has no
/// record at all.
///
/// Reads the same file just as shallowly and just as tolerantly: a missing,
/// unreadable or unparseable receipt is an empty list, never an error, and an
/// unrecognized harness id is skipped. The result is ordered by
/// [`HarnessKind`]'s own declaration order, so it never depends on the row
/// order `install` happened to leave behind.
pub fn harnesses_with_hooks(path: &Path) -> Vec<HarnessKind> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let Some(installs) = value.get("installs").and_then(|v| v.as_array()) else {
        return Vec::new();
    };

    let mut present: HashSet<&'static str> = HashSet::new();
    for install in installs {
        let hooks = install
            .get("parts")
            .and_then(|p| p.get("hooks"))
            .and_then(|h| h.as_bool())
            .unwrap_or(false);
        if !hooks {
            continue;
        }
        if let Some(id) = install.get("harness").and_then(|v| v.as_str())
            && let Some(kind) = HarnessKind::from_id(id)
        {
            present.insert(kind.id());
        }
    }

    HarnessKind::ALL
        .into_iter()
        .filter(|k| present.contains(k.id()))
        .collect()
}

// --- skill delivery in the install receipt ----------------------------------
//
// The cli owns the receipt's model, but two writers outside it touch the
// same file: the bridge records when its harness asked for `skills/list`,
// and the session hook counts sessions and decides the delivery. Every
// writer holds `installs.json.lock` across its load, change and save, so no
// write is lost between them.

/// The receipt format [`record_skills_list_seen`] knows how to edit. Mirrors
/// the cli's own `FORMAT`; a file with another format is left alone.
const INSTALL_RECEIPT_FORMAT: u64 = 1;

/// How long the bridge waits for the receipt lock before it skips a record.
const LIST_RECORD_WAIT: std::time::Duration = std::time::Duration::from_millis(200);

/// A stored `skills_list_seen_at` younger than this is not written again.
const LIST_RECORD_THROTTLE_SECONDS: i64 = 60;

/// A stored `skills_list_seen_at` more than this far in the future came
/// from a wrong clock and is written again.
const LIST_RECORD_FUTURE_SECONDS: i64 = 86_400;

/// How often [`lock_install_receipt`] tries the lock while it waits.
const LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// Take the lock every install receipt writer shares: `installs.json.lock`
/// beside `install_receipt`, created when missing and never truncated.
/// Tries once, then every 10 ms until `wait` has passed; `Ok(None)` when
/// another handle still holds it then. The lock is held until the returned
/// file drops. A process under the write fence (inside an app package) gets
/// a `PermissionDenied` error and no file is made.
///
/// The lock belongs to an open file, not to a thread or process: a second
/// call in the same process while the first file is alive waits too, so a
/// holder must never take it again.
pub fn lock_install_receipt(
    install_receipt: &Path,
    wait: std::time::Duration,
) -> std::io::Result<Option<std::fs::File>> {
    lock_install_receipt_in(install_receipt, wait, config::fence())
}

/// [`lock_install_receipt`] under `fence`, the process's own one in
/// production.
fn lock_install_receipt_in(
    install_receipt: &Path,
    wait: std::time::Duration,
    fence: Option<&config::WriteFence>,
) -> std::io::Result<Option<std::fs::File>> {
    let mut name = install_receipt
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "installs.json".into());
    name.push(".lock");
    let lock_path = install_receipt.with_file_name(name);
    // Before anything is created: inside an app package a new lock file
    // under AppData would land in the package's private copy.
    config::write_fence::check_io(fence, &lock_path)?;
    if let Some(parent) = lock_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        std::thread::sleep(LOCK_POLL.min(deadline - now));
    }
}

/// The user-scope row of `kind` in a parsed receipt.
fn user_row(value: &serde_json::Value, kind: HarnessKind) -> Option<&serde_json::Value> {
    value
        .get("installs")?
        .as_array()?
        .iter()
        .find(|row| is_user_row(row, kind))
}

/// Whether a receipt row is `kind`'s user-scope row.
fn is_user_row(row: &serde_json::Value, kind: HarnessKind) -> bool {
    row.get("harness").and_then(|v| v.as_str()) == Some(kind.id())
        && row.get("scope").and_then(|v| v.as_str()) == Some("user")
}

/// The receipt at `path` as raw JSON; `None` when it is missing, unreadable
/// or not JSON.
fn read_install_receipt(path: &Path) -> Option<serde_json::Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A stamp field of a receipt row; `None` when absent, null or unreadable.
fn row_stamp(row: &serde_json::Value, key: &str) -> Option<Stamp> {
    row.get(key)
        .and_then(|v| v.as_str())
        .and_then(crate::time::parse_lenient_stamp)
}

/// Record that `kind`'s own bridge answered a `skills/list` at `now`: set
/// `skills_list_seen_at` on the harness's user-scope row and nothing else.
/// The file is edited as raw JSON, so every other key and row keeps its
/// meaning, even ones a newer binary wrote.
///
/// Best-effort and quick, since it runs inside the bridge: it waits at most
/// 200 ms for the receipt lock. `Ok(false)` when nothing was written: no
/// user row for the harness, a stored value under 60 s old, a busy lock, an
/// unknown format, or a missing or corrupt file. A stored value up to one
/// day in the future counts as under 60 s old (small clock skew); one
/// further ahead came from a wrong clock and is overwritten.
pub fn record_skills_list_seen(
    install_receipt: &Path,
    kind: HarnessKind,
    now: Stamp,
) -> std::io::Result<bool> {
    if !install_receipt.exists() {
        return Ok(false);
    }
    let Some(_lock) = lock_install_receipt(install_receipt, LIST_RECORD_WAIT)? else {
        return Ok(false);
    };
    let Some(mut value) = read_install_receipt(install_receipt) else {
        return Ok(false);
    };
    if value.get("format").and_then(|v| v.as_u64()) != Some(INSTALL_RECEIPT_FORMAT) {
        return Ok(false);
    }
    let Some(row) = value
        .get_mut("installs")
        .and_then(|v| v.as_array_mut())
        .and_then(|rows| rows.iter_mut().find(|row| is_user_row(row, kind)))
    else {
        return Ok(false);
    };
    if let Some(stored) = row_stamp(row, "skills_list_seen_at")
        && (-LIST_RECORD_FUTURE_SECONDS..LIST_RECORD_THROTTLE_SECONDS)
            .contains(&now.since(stored).num_seconds())
    {
        return Ok(false);
    }
    let Some(row) = row.as_object_mut() else {
        return Ok(false);
    };
    row.insert(
        "skills_list_seen_at".to_string(),
        crate::time::serde::stamp_json(now),
    );
    let mut text = serde_json::to_string_pretty(&value).map_err(std::io::Error::other)?;
    text.push('\n');
    config::save_bytes(install_receipt, text.as_bytes()).map_err(std::io::Error::other)?;
    Ok(true)
}

/// How `kind` gets its skills, by its user-scope row in the install receipt.
/// A user row without the field reads [`SkillDelivery::Files`], as does a
/// value this binary does not know. `None` when there is no user row or the
/// file cannot be read. Project-scope rows never switch delivery.
pub fn skill_delivery(install_receipt: &Path, kind: HarnessKind) -> Option<SkillDelivery> {
    let value = read_install_receipt(install_receipt)?;
    let row = user_row(&value, kind)?;
    Some(row_delivery(row).unwrap_or(SkillDelivery::Files))
}

/// The `skills_delivery` field of a row as stored: `None` when absent or
/// unknown.
fn row_delivery(row: &serde_json::Value) -> Option<SkillDelivery> {
    row.get("skills_delivery")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
}

/// `kind`'s user-scope row as the session decision reads it
/// ([`crate::harness::skill_delivery::session_decision`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRow {
    /// The delivery as stored: `None` when the row has none or it is null,
    /// which [`crate::harness::skill_delivery::decide`] reads as files; a
    /// value this binary does not know reads [`SkillDelivery::Files`], as in
    /// [`skill_delivery`].
    pub delivery: Option<SkillDelivery>,
    /// The row's evidence. `anthropic_base_url_set` is always false here;
    /// the caller fills it from its own environment.
    pub evidence: DeliveryEvidence,
    /// The row has the MCP part (`parts.mcp`); absent reads false.
    pub mcp_part: bool,
}

/// `kind`'s user-scope row as the session decision reads it. `None` when
/// there is no user row or the file cannot be read.
pub fn delivery_row(install_receipt: &Path, kind: HarnessKind) -> Option<DeliveryRow> {
    let value = read_install_receipt(install_receipt)?;
    let row = user_row(&value, kind)?;
    let sessions_since_seen = row
        .get("sessions_since_seen")
        .and_then(|v| v.as_u64())
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
        .unwrap_or(0);
    let delivery = match row.get("skills_delivery") {
        None | Some(serde_json::Value::Null) => None,
        Some(_) => Some(row_delivery(row).unwrap_or(SkillDelivery::Files)),
    };
    let mcp_part = row
        .get("parts")
        .and_then(|p| p.get("mcp"))
        .and_then(|m| m.as_bool())
        .unwrap_or(false);
    Some(DeliveryRow {
        delivery,
        evidence: DeliveryEvidence {
            skills_list_seen_at: row_stamp(row, "skills_list_seen_at"),
            sessions_since_seen,
            last_session_start: row_stamp(row, "last_session_start"),
            anthropic_base_url_set: false,
        },
        mcp_part,
    })
}

/// Harnesses whose user-scope row says `skills_delivery: "mcp"`, in
/// [`HarnessKind`]'s declaration order. A project-scope row never counts. A
/// missing or unreadable receipt is an empty list.
pub fn harnesses_with_mcp_skills(install_receipt: &Path) -> Vec<HarnessKind> {
    let Some(value) = read_install_receipt(install_receipt) else {
        return Vec::new();
    };
    HarnessKind::ALL
        .into_iter()
        .filter(|kind| user_row(&value, *kind).and_then(row_delivery) == Some(SkillDelivery::Mcp))
        .collect()
}

// --- shared skills folders: one owner ---------------------------------------
//
// One rule for every function below: only the skill writers take part, and
// `writers = harnesses minus skills_over_mcp`. A harness that reads skills
// over MCP keeps its commands, agents and MCP servers but writes no skill
// file, so it neither owns nor covers a skills folder: a harness it covered
// writes its own copy, and its rows in a folder another writer owns go to
// that writer. Only which harness is gone ([`stranded_skills`]) still asks
// the whole installed list.

/// The harnesses that write skill files: `harnesses` without those in
/// `skills_over_mcp`, in the order given.
fn skill_writers(harnesses: &[HarnessKind], skills_over_mcp: &[HarnessKind]) -> Vec<HarnessKind> {
    harnesses
        .iter()
        .copied()
        .filter(|h| !skills_over_mcp.contains(h))
        .collect()
}

/// `desired` without its skills files, for a harness that reads skills over
/// MCP. Its recorded skill rows then retire like a dropped artifact.
fn without_skills(mut desired: DesiredSet) -> DesiredSet {
    desired.files.retain(|k, _| !is_skills_key(k));
    desired
}

/// The user skills folder `harness` writes provisioned skills into.
fn skills_folder(harness: HarnessKind) -> Option<PathBuf> {
    artifact_base(harness, ArtifactType::Skills).ok().flatten()
}

/// The installed harness that covers `harness` because it reads a skills
/// folder, other than its own write folder, that the other one writes (Cursor
/// reads `~/.claude/skills`, which Claude Code writes). The first match in
/// [`HarnessKind::ALL`] order wins.
fn read_cover(harness: HarnessKind, installed: &[HarnessKind]) -> Option<HarnessKind> {
    let own = skills_folder(harness)?;
    let reads: Vec<PathBuf> = harness
        .profile()
        .skills_reads
        .iter()
        .map(|r| r.resolve())
        .filter(|p| *p != own)
        .collect();
    if reads.is_empty() {
        return None;
    }
    HarnessKind::ALL.into_iter().find(|&other| {
        other != harness
            && installed.contains(&other)
            && skills_folder(other).is_some_and(|f| reads.contains(&f))
    })
}

/// The harness that owns `harness`'s provisioned skills, or `None` when
/// `harness` is the owner itself. Among `installed`, the owner of a skills
/// folder is the first harness in [`HarnessKind::ALL`] order that writes it
/// and is not covered by a read; every other installed harness that writes the
/// folder, or reads it and so is covered, provisions nothing of its own and
/// reports under the owner. Commands and agents never take part: the
/// harnesses that can be covered keep none.
fn skills_owner(harness: HarnessKind, installed: &[HarnessKind]) -> Option<HarnessKind> {
    if let Some(by) = read_cover(harness, installed) {
        return Some(by);
    }
    let own = skills_folder(harness)?;
    for other in HarnessKind::ALL {
        if !installed.contains(&other) {
            continue;
        }
        if other == harness {
            return None;
        }
        if skills_folder(other) == Some(own.clone()) && read_cover(other, installed).is_none() {
            return Some(other);
        }
    }
    None
}

/// Whether a receipt key names a skills file.
fn is_skills_key(key: &str) -> bool {
    key.starts_with("skills/")
}

/// Whether a receipt state records any skills file.
fn holds_skills(state: &HarnessState) -> bool {
    state.files.keys().any(|k| is_skills_key(k))
}

/// The ownership moves a receipt still owes, as `(owner, from)` pairs in
/// `ALL` order: for each installed harness that owns its skills folder, every
/// other harness whose row records skills in that same folder (a covered
/// installed one, or one no longer installed) and still holds `skills/` rows.
/// A folder's records belong to the folder, not the row.
fn handover_sources(
    receipt: &ProvisionReceipt,
    installed: &[HarnessKind],
) -> Vec<(HarnessKind, HarnessKind)> {
    let mut moves = Vec::new();
    for owner in HarnessKind::ALL {
        if !installed.contains(&owner) || skills_owner(owner, installed).is_some() {
            continue;
        }
        let Some(folder) = skills_folder(owner) else {
            continue;
        };
        for from in HarnessKind::ALL {
            if from == owner || skills_folder(from).as_ref() != Some(&folder) {
                continue;
            }
            if installed.contains(&from) && skills_owner(from, installed).is_none() {
                continue;
            }
            if receipt.harnesses.get(from.id()).is_some_and(holds_skills) {
                moves.push((owner, from));
            }
        }
    }
    moves
}

/// Carry out [`handover_sources`]: the departed or covered row's skills rows
/// replace the owner's older ones (it was the last writer), and only those
/// rows leave it - commands, agents and MCP records stay where they are.
fn hand_over_skills(receipt: &mut ProvisionReceipt, installed: &[HarnessKind]) {
    let mut cleared: Vec<HarnessKind> = Vec::new();
    for (owner, from) in handover_sources(receipt, installed) {
        let Some(st) = receipt.harnesses.get_mut(from.id()) else {
            continue;
        };
        let keys: Vec<String> = st
            .files
            .keys()
            .filter(|k| is_skills_key(k))
            .cloned()
            .collect();
        let moved: Vec<(String, InstalledFile)> = keys
            .into_iter()
            .filter_map(|k| st.files.remove(&k).map(|v| (k, v)))
            .collect();
        let state = receipt.harnesses.entry(owner.id().to_string()).or_default();
        if !cleared.contains(&owner) {
            cleared.push(owner);
            state.files.retain(|k, _| !is_skills_key(k));
        }
        state.files.extend(moved);
    }
}

/// Whether the receipt still holds skills rows that belong to somebody else
/// now: an owner's folder recorded under another row, a covered writer that
/// still records skills, or stranded skills. `writers` is `installed` without
/// the harnesses that read skills over MCP.
fn skills_records_misplaced(
    receipt: &ProvisionReceipt,
    installed: &[HarnessKind],
    writers: &[HarnessKind],
) -> bool {
    writers.iter().any(|&h| {
        skills_owner(h, writers).is_some()
            && receipt.harnesses.get(h.id()).is_some_and(holds_skills)
    }) || !handover_sources(receipt, writers).is_empty()
        || !stranded_skills(receipt, installed, writers).is_empty()
}

/// Provisioned skills a departed harness left in a folder that no installed
/// owner writes but an installed harness still reads (Claude Code
/// uninstalled, Cursor still reading `~/.claude/skills`; or Codex
/// uninstalled while Cursor, covered by Claude Code, is the only writer of
/// `~/.agents/skills`), so they would keep loading with nobody to retire
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrandedSkills {
    /// The departed harness whose receipt row still records the files.
    pub harness: HarnessKind,
    /// The first installed harness, in [`HarnessKind::ALL`] order, that reads
    /// the folder.
    pub read_by: HarnessKind,
    /// The folder the files sit in.
    pub folder: PathBuf,
    /// How many skills files the row records there.
    pub files: usize,
}

/// Every departed harness's skills records that are stranded, in
/// [`HarnessKind::ALL`] order. Read on a receipt the hand-over already ran
/// on: a folder an owner among `writers` writes has its records moved to
/// that owner instead. A folder nobody installed reads is left as it was.
/// A harness in `installed` is never departed, also when it reads skills
/// over MCP and so is not in `writers`: its own reconcile retires its rows.
fn stranded_skills(
    receipt: &ProvisionReceipt,
    installed: &[HarnessKind],
    writers: &[HarnessKind],
) -> Vec<StrandedSkills> {
    let mut out = Vec::new();
    for gone in HarnessKind::ALL {
        if installed.contains(&gone) {
            continue;
        }
        let Some(state) = receipt.harnesses.get(gone.id()) else {
            continue;
        };
        let files = state.files.keys().filter(|k| is_skills_key(k)).count();
        if files == 0 {
            continue;
        }
        let Some(folder) = skills_folder(gone) else {
            continue;
        };
        // Only an installed owner takes the records over (the hand-over); a
        // writer that is itself read-covered provisions nothing of its own
        // (Cursor under Claude Code after Codex left ~/.agents/skills).
        if writers.iter().any(|&h| {
            skills_folder(h).as_ref() == Some(&folder) && skills_owner(h, writers).is_none()
        }) {
            continue;
        }
        let reader = HarnessKind::ALL.into_iter().find(|h| {
            installed.contains(h)
                && h.profile()
                    .skills_reads
                    .iter()
                    .any(|r| r.resolve() == folder)
        });
        if let Some(read_by) = reader {
            out.push(StrandedSkills {
                harness: gone,
                read_by,
                folder,
                files,
            });
        }
    }
    out
}

/// Retire every skills file `state` records for `harness` (reconcile against
/// an empty desired set: a clean copy is removed, an edited one renamed to
/// `.bak`), then drop those records. Commands, agents and MCP records stay.
fn retire_skills_rows(
    harness: HarnessKind,
    state: &mut HarnessState,
    notices: &mut Vec<String>,
    seen: &mut HashSet<String>,
) -> Vec<ArtifactAction> {
    let mut actions = Vec::new();
    if !holds_skills(state) {
        return actions;
    }
    let mut skills_only = HarnessState {
        files: state
            .files
            .iter()
            .filter(|(k, _)| is_skills_key(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        ..HarnessState::default()
    };
    if let Ok((acts, rec_notices)) = reconcile_harness(
        harness,
        &DesiredSet::default(),
        &mut skills_only,
        &mut DeferringMcpRunner,
    ) {
        actions = acts;
        for notice in rec_notices {
            push_notice(notices, seen, notice);
        }
    }
    state.files.retain(|k, _| !is_skills_key(k));
    actions
}

// --- skill engrams as files ------------------------------------------------
//
// A skill engram lives in the index, so only a running daemon can hand its
// bytes out. The daemon serves the machine's skill engrams (file and virtual
// domains alike) as [`ServedSkill`]s, and they are copied for a harness that
// reads skills from disk next to the folder skills. With no daemon the run
// knows nothing about them ([`EngramSkills::Unknown`]) and keeps every copy
// already there exactly as it is.

/// The skill engrams a run copies as files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngramSkills {
    /// The daemon's listing: every skill engram this machine's decisions
    /// serve ([`SkillOrigin::Engram`]), with each file's digest and, for the
    /// skills this run asked for, its bytes. A skill missing here is retired
    /// like any dropped artifact.
    Known(Vec<ServedSkill>),
    /// No daemon answered: no skill engram copy is written, rewritten or
    /// retired.
    Unknown,
}

/// The notice an apply raises when it kept skill engram copies because it
/// had no listing: no daemon answered in time, the daemon was skipped on
/// purpose, or its listing failed.
pub const ENGRAM_SKILLS_UNKNOWN_NOTICE: &str =
    "Skill engrams were not updated. They could not be read from a running Crystalline server.";

/// The domain a skill engram belongs to, `None` for any other skill.
fn engram_domain(skill: &ServedSkill) -> Option<&str> {
    match &skill.origin {
        SkillOrigin::Engram { domain, .. } => Some(domain),
        _ => None,
    }
}

/// One domain's skill engrams: the domain, then each skill's name with its
/// files.
type DomainEngramFiles = (String, Vec<(String, Vec<ArtifactFile>)>);

/// The skill engrams of `listing` with their files, grouped by domain in the
/// order the domains first appear.
fn engram_files_by_domain(listing: &[ServedSkill]) -> Vec<DomainEngramFiles> {
    let mut out: Vec<DomainEngramFiles> = Vec::new();
    for skill in listing {
        let Some(domain) = engram_domain(skill) else {
            continue;
        };
        let files = skill_engram_files(skill);
        if files.is_empty() {
            continue;
        }
        let at = match out.iter().position(|(d, _)| d == domain) {
            Some(at) => at,
            None => {
                out.push((domain.to_string(), Vec::new()));
                out.len() - 1
            }
        };
        out[at].1.push((skill.name.clone(), files));
    }
    out
}

/// The receipt's form of a listing ([`ProvisionReceipt::engram_skills`]):
/// domain to each file's key and digest.
fn engram_digests(listing: &[ServedSkill]) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (domain, skills) in engram_files_by_domain(listing) {
        let files = out.entry(domain).or_default();
        for (_, skill_files) in skills {
            for file in skill_files {
                files.insert(stamp_key(&file), file.sha256);
            }
        }
    }
    out
}

/// Whether the receipt row `key` of `row` is a skill engram's copy: its
/// source's key is listed under its own domain in
/// [`ProvisionReceipt::engram_copies`].
fn is_engram_row(
    engram_copies: &BTreeMap<String, BTreeSet<String>>,
    key: &str,
    row: &InstalledFile,
) -> bool {
    engram_copies
        .get(&row.domain)
        .is_some_and(|keys| keys.contains(row.source_key(key)))
}

/// The keys of every skill engram file `listing` names, by domain
/// ([`ProvisionReceipt::engram_copies`]).
fn engram_copy_keys(listing: &[ServedSkill]) -> BTreeMap<String, BTreeSet<String>> {
    engram_digests(listing)
        .into_iter()
        .map(|(domain, files)| (domain, files.into_keys().collect()))
        .collect()
}

/// Join each domain's selected folder artifacts with its skill engrams, in
/// `global`'s declaration order (the collision order [`desired_set`] keeps),
/// then the domains `global` does not name, in listing order. A virtual
/// domain gets an entry of its own. A skill engram wins a name it shares
/// with a folder skill of its own domain, with one notice naming the folder
/// skill (the rule the daemon serves by).
fn with_engram_files(
    global: &GlobalConfig,
    selected: Vec<DomainArtifacts>,
    listing: &[ServedSkill],
    notices: &mut Vec<String>,
    seen: &mut HashSet<String>,
) -> Vec<DomainArtifacts> {
    let mut engrams = engram_files_by_domain(listing);
    let mut folders = selected;
    let mut out = Vec::new();
    let mut join = |domain: &str,
                    folder: Option<DomainArtifacts>,
                    skills: Vec<(String, Vec<ArtifactFile>)>| {
        let mut artifacts = folder.unwrap_or_else(|| DomainArtifacts {
            domain: domain.to_string(),
            files: Vec::new(),
            mcps: Vec::new(),
        });
        for (name, files) in skills {
            let key = clash::fold(&skill_key(&name));
            let before = artifacts.files.len();
            artifacts
                .files
                .retain(|f| clash::fold(&artifact_key(f)) != key);
            if artifacts.files.len() != before {
                push_notice(
                    notices,
                    seen,
                    format!(
                        "the `{domain}` domain has a skill engram and a folder skill both named `{name}`, so the skill engram is copied and the folder skill is not."
                    ),
                );
            }
            artifacts.files.extend(files);
        }
        out.push(artifacts);
    };
    for name in global.domains.keys() {
        let folder = folders
            .iter()
            .position(|a| &a.domain == name)
            .map(|at| folders.remove(at));
        let skills = engrams
            .iter()
            .position(|(d, _)| d == name)
            .map(|at| engrams.remove(at).1);
        if folder.is_none() && skills.is_none() {
            continue;
        }
        join(name, folder, skills.unwrap_or_default());
    }
    for folder in folders {
        let domain = folder.domain.clone();
        join(&domain, Some(folder), Vec::new());
    }
    for (domain, skills) in engrams {
        join(&domain, None, skills);
    }
    out
}

/// The harnesses that write their own skills folder: in `writers` and not
/// covered by another writer ([`skills_owner`]).
fn skill_folder_owners(writers: &[HarnessKind]) -> Vec<HarnessKind> {
    writers
        .iter()
        .copied()
        .filter(|&h| skills_owner(h, writers).is_none())
        .collect()
}

/// The skill engram rows of `state` an apply without a listing keeps as they
/// are ([`unmixed`]).
fn kept_engram_rows(
    state: &HarnessState,
    engram_copies: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeMap<String, InstalledFile> {
    let mut rows = state.files.clone();
    rows.retain(|key, row| is_engram_row(engram_copies, key, row));
    unmixed(rows)
}

/// `rows` to be kept, without the files of a second skill in one folder
/// (0.38.1 and older mixed two of one name): the folder stays with the skill
/// whose `SKILL.md` it has, else with the first one. The other one's files belong to no skill there,
/// and its bytes bring them back in a folder of their own.
fn unmixed(rows: BTreeMap<String, InstalledFile>) -> BTreeMap<String, InstalledFile> {
    let mut holders: BTreeMap<String, SkillCopy<'_>> = BTreeMap::new();
    let skill_md = |key: &str| clash::split_skill_key(key).is_some_and(|(_, p)| p == "SKILL.md");
    let (first, then): (Vec<_>, Vec<_>) = rows.iter().partition(|(key, _)| skill_md(key));
    for (key, row) in first.into_iter().chain(then) {
        if let Some(copy) = row_copy(key, row) {
            holders.entry(clash::fold(copy.folder)).or_insert(copy);
        }
    }
    let foreign: BTreeSet<String> = rows
        .iter()
        .filter(|(key, row)| {
            row_copy(key, row).is_some_and(|copy| {
                holders
                    .get(&clash::fold(copy.folder))
                    .is_some_and(|h| h.domain != copy.domain || h.skill != copy.skill)
            })
        })
        .map(|(key, _)| key.clone())
        .collect();
    drop(holders);
    let mut rows = rows;
    rows.retain(|key, _| !foreign.contains(key));
    rows
}

/// Take every skill engram row out of the receipt, for an apply that knows
/// no listing: harness id to its rows. A harness in `skills_over_mcp` keeps
/// its rows in place, so they retire like its other skill files even
/// without a listing: a retire needs no bytes, and a harness that reads
/// skills over MCP keeps no skill files.
fn take_engram_rows(
    receipt: &mut ProvisionReceipt,
    skills_over_mcp: &[HarnessKind],
) -> BTreeMap<String, BTreeMap<String, InstalledFile>> {
    let mut taken = BTreeMap::new();
    for (id, state) in receipt.harnesses.iter_mut() {
        if HarnessKind::from_id(id).is_some_and(|h| skills_over_mcp.contains(&h)) {
            continue;
        }
        let rows = kept_engram_rows(state, &receipt.engram_copies);
        if rows.is_empty() {
            continue;
        }
        state.files.retain(|key, _| !rows.contains_key(key));
        taken.insert(id.clone(), rows);
    }
    taken
}

/// The artifact key of the skill `name`: `skills/<name>`.
fn skill_key(name: &str) -> String {
    [ArtifactType::Skills.id(), "/", name].concat()
}

/// The receipt key prefix of every file of the skill `name`:
/// `skills/<name>/`.
fn skill_dir_prefix(name: &str) -> String {
    [ArtifactType::Skills.id(), "/", name, "/"].concat()
}

/// Where a receipt row or a desired file of a skill sits and what it is a
/// copy of: the folder's name, the domain and the skill's own name.
fn skill_copy<'a>(key: &'a str, domain: &'a str, source_key: &'a str) -> Option<SkillCopy<'a>> {
    Some(SkillCopy {
        folder: clash::split_skill_key(key)?.0,
        domain,
        skill: clash::split_skill_key(source_key)?.0,
    })
}

/// See [`skill_copy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SkillCopy<'a> {
    folder: &'a str,
    domain: &'a str,
    skill: &'a str,
}

/// [`skill_copy`] of a receipt row.
fn row_copy<'a>(key: &'a str, row: &'a InstalledFile) -> Option<SkillCopy<'a>> {
    skill_copy(key, &row.domain, row.source_key(key))
}

/// [`skill_copy`] of a desired file.
fn desired_copy<'a>(key: &'a str, file: &'a DesiredFile) -> Option<SkillCopy<'a>> {
    let source_key = file.renamed_from.as_ref().map_or(key, |s| s.key.as_str());
    skill_copy(key, &file.domain, source_key)
}

/// `desired` without every skill the rows of `kept` stand in the way of: one
/// whose folder a kept copy has, so it is not overwritten, and one that is
/// the kept skill itself (a skill engram's folder skill of the same name),
/// so it does not come a second time under another name.
fn without_kept_skills(
    mut desired: DesiredSet,
    kept: &BTreeMap<String, InstalledFile>,
) -> DesiredSet {
    let copies: Vec<SkillCopy<'_>> = kept
        .iter()
        .filter_map(|(k, row)| row_copy(k, row))
        .collect();
    let folders: BTreeSet<String> = copies.iter().map(|c| clash::fold(c.folder)).collect();
    let skills: BTreeSet<(&str, String)> = copies
        .iter()
        .map(|c| (c.domain, clash::fold(c.skill)))
        .collect();
    if !folders.is_empty() {
        desired.files.retain(|key, file| {
            desired_copy(key, file).is_none_or(|c| {
                !folders.contains(&clash::fold(c.folder))
                    && !skills.contains(&(c.domain, clash::fold(c.skill)))
            })
        });
    }
    desired
}

/// Take the rows out of `state` that hold a skill engram under a name it no
/// longer has while the bytes for its new folder did not come: the old copy
/// then stays whole until they do. Only where the new folder does not hold
/// the skill yet and nothing in `desired` wants the old one. What `desired`
/// holds of the skill leaves it: an empty file needs no bytes and would
/// start the new folder alone.
fn take_waiting_rows(
    state: &mut HarnessState,
    listing: &[ServedSkill],
    names: &SkillNames,
    desired: &mut DesiredSet,
) -> BTreeMap<String, InstalledFile> {
    let mut taken = BTreeMap::new();
    if !holds_skills(state) {
        return taken;
    }
    let wanted: BTreeSet<String> = desired
        .files
        .iter()
        .filter_map(|(key, file)| desired_copy(key, file))
        .map(|c| clash::fold(c.folder))
        .collect();
    for (domain, skills) in engram_files_by_domain(listing) {
        for (name, files) in skills {
            let Some(copy) = names.copy_of(&domain, &name) else {
                continue;
            };
            if !files.iter().any(ArtifactFile::is_unfetched)
                || files
                    .iter()
                    .all(|f| names.holds(Some(state), &domain, &stamp_key(f), &f.sha256))
            {
                continue;
            }
            let old: Vec<String> = state
                .files
                .iter()
                .filter(|(key, row)| {
                    row_copy(key, row).is_some_and(|c| {
                        c.domain == domain
                            && c.skill == name
                            && c.folder != copy
                            && !wanted.contains(&clash::fold(c.folder))
                    })
                })
                .map(|(key, _)| key.clone())
                .collect();
            if !old.is_empty() {
                desired.files.retain(|key, file| {
                    desired_copy(key, file).is_none_or(|c| c.domain != domain || c.skill != name)
                });
            }
            for key in old {
                if let Some(row) = state.files.get(&key) {
                    taken.insert(key, row.clone());
                }
            }
        }
    }
    let taken = unmixed(taken);
    state.files.retain(|key, _| !taken.contains_key(key));
    taken
}

/// Empty every skill folder that goes from one skill to another, before
/// `desired` is written into it: a folder recorded for another domain or
/// another skill, or under another spelling that is the same folder on a
/// disk that ignores letter case. Writing file by file over the old skill
/// would leave a mix wherever one file cannot be written (its bytes did not
/// come, the disk refuses). A folder that already holds exactly the desired
/// bytes only changes its record. Where an old file cannot be taken away,
/// the new skill stays out of `desired`.
fn clear_changed_skill_folders(
    harness: HarnessKind,
    state: &mut HarnessState,
    desired: &mut DesiredSet,
    notices: &mut Vec<String>,
    seen: &mut HashSet<String>,
) -> Vec<ArtifactAction> {
    let mut wanted: BTreeMap<String, (SkillCopy<'_>, BTreeMap<&str, &str>)> = BTreeMap::new();
    for (key, file) in &desired.files {
        if let Some(copy) = desired_copy(key, file) {
            wanted
                .entry(clash::fold(copy.folder))
                .or_insert_with(|| (copy, BTreeMap::new()))
                .1
                .insert(key, &file.sha256);
        }
    }
    let mut old: BTreeMap<String, BTreeMap<String, InstalledFile>> = BTreeMap::new();
    for (key, row) in &state.files {
        if let Some(copy) = row_copy(key, row) {
            old.entry(clash::fold(copy.folder))
                .or_default()
                .insert(key.clone(), row.clone());
        }
    }
    old.retain(|folder, rows| {
        let Some((copy, files)) = wanted.get(folder) else {
            return false;
        };
        let changed = rows
            .iter()
            .any(|(key, row)| row_copy(key, row).is_some_and(|c| c != *copy));
        let same_bytes = rows.len() == files.len()
            && rows
                .iter()
                .all(|(key, row)| files.get(key.as_str()) == Some(&row.sha256.as_str()));
        changed && !same_bytes
    });
    let mut actions = Vec::new();
    for (folder, rows) in old {
        for key in rows.keys() {
            state.files.remove(key);
        }
        let mut leaving = HarnessState {
            files: rows,
            ..HarnessState::default()
        };
        actions.extend(retire_skills_rows(harness, &mut leaving, notices, seen));
        if !leaving.files.is_empty() {
            state.files.extend(leaving.files);
            desired.files.retain(|key, file| {
                desired_copy(key, file).is_none_or(|c| clash::fold(c.folder) != folder)
            });
        }
    }
    actions
}

/// The digest of every skill engram file whose owner already holds it: for
/// each skill of `listing`, record its files when each one was fetched, or
/// when every skill folder owner in `owners` has a row for it with that
/// digest from that domain. A skill with a file left unwritten for want of
/// its bytes is left out, so the next session start sees a change and asks
/// for the bytes.
fn settled_engram_digests(
    listing: &[ServedSkill],
    receipt: &ProvisionReceipt,
    names: &SkillNames,
    owners: &[HarnessKind],
) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (domain, skills) in engram_files_by_domain(listing) {
        for (_, files) in skills {
            let settled = files.iter().all(|file| {
                file.generated.is_some()
                    || owners.iter().all(|h| {
                        let state = receipt.harnesses.get(h.id());
                        names.holds(state, &domain, &stamp_key(file), &file.sha256)
                    })
            });
            if settled {
                let entry = out.entry(domain.clone()).or_default();
                for file in files {
                    entry.insert(stamp_key(&file), file.sha256);
                }
            }
        }
    }
    out
}

/// [`ProvisionReceipt::engram_skills`] without every skill that some skill
/// folder owner in `owners` does not hold at its recorded digest, for an
/// apply without a listing. Such an apply cannot write a copy for a harness
/// that just started writing skill files (newly installed, or back from
/// mcp); the skill then reads as unsettled, and the next start with a
/// daemon asks for its bytes.
fn still_held_engram_digests(
    receipt: &ProvisionReceipt,
    names: &SkillNames,
    owners: &[HarnessKind],
) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for (domain, files) in &receipt.engram_skills {
        let mut by_skill: BTreeMap<&str, Vec<(&String, &String)>> = BTreeMap::new();
        for (key, sha) in files {
            let skill = clash::split_skill_key(key).map_or(key.as_str(), |(name, _)| name);
            by_skill.entry(skill).or_default().push((key, sha));
        }
        let mut kept = BTreeMap::new();
        for (skill, files) in by_skill {
            // A skill a clash leaves out now may still have the copy this
            // apply had to keep; the next listing retires it.
            let left_behind = names.copy_of(domain, skill).is_none()
                && receipt.harnesses.values().any(|state| {
                    state.files.iter().any(|(key, row)| {
                        row_copy(key, row).is_some_and(|c| c.domain == domain && c.skill == skill)
                    })
                });
            let held = !left_behind
                && files.iter().all(|(key, sha)| {
                    owners
                        .iter()
                        .all(|h| names.holds(receipt.harnesses.get(h.id()), domain, key, sha))
                });
            if held {
                kept.extend(files.into_iter().map(|(k, v)| (k.clone(), v.clone())));
            }
        }
        if !kept.is_empty() {
            out.insert(domain.clone(), kept);
        }
    }
    out
}

/// The skill engrams of `listing` (a digest-only listing) whose bytes the
/// next [`apply`] needs, as `(domain, name)` pairs: a skill whose digests
/// differ from what the receipt at `receipt_path` recorded as settled, and
/// with `stat_copies` also one that a skill folder owner among `harnesses`
/// (without `skills_over_mcp`) does not hold at those digests or whose copy
/// is missing on disk (one stat per file, no file read). So does a skill
/// whose copy gets another name than the receipt recorded, because a clash
/// with another domain of `global` began, ended or changed: its new folder
/// needs every byte. A skill a clash leaves out is never asked for. An
/// unreadable receipt asks for every skill. A copy someone edited is not found here
/// (that would mean reading it); it is kept until the skill changes.
///
/// A session start passes `stat_copies: false` and asks only for what its
/// prefilter also sees: a digest difference, a changed name, or a skill folder owner with no
/// receipt entry yet or one recorded as reading skills over MCP (a harness
/// that starts writing skill files). A copy a person's own file
/// keeps out, one whose write failed, or one that was deleted would
/// otherwise fetch bytes at every start that no apply uses. An explicit
/// apply passes `true`, writes a deleted copy again and names a kept-out
/// one in its notices.
pub fn engram_skills_to_fetch(
    global: &GlobalConfig,
    receipt_path: &Path,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
    listing: &[ServedSkill],
    stat_copies: bool,
) -> Vec<(String, String)> {
    let mut receipt = load(receipt_path).unwrap_or_default();
    let writers = skill_writers(harnesses, skills_over_mcp);
    hand_over_skills(&mut receipt, &writers);
    let owners = skill_folder_owners(&writers);
    // The two owner changes the session prefilter wakes on itself: an owner
    // with no receipt entry yet, or one recorded as reading skills over MCP.
    // Its copies need bytes even when no digest moved.
    let owner_starts = owners.iter().any(|h| {
        receipt
            .harnesses
            .get(h.id())
            .is_none_or(|st| st.skills_over_mcp)
    });
    let names = skill_names_on_disk(global, listing);
    let mut out = Vec::new();
    for (domain, skills) in engram_files_by_domain(listing) {
        let recorded = receipt.engram_skills.get(&domain);
        for (name, files) in skills {
            let Some(copy) = names.copy_of(&domain, &name) else {
                continue; // left out: no copy, no bytes
            };
            let recorded_copy = receipt
                .skill_names
                .get(&domain)
                .and_then(|copies| copies.get(&name));
            let renamed = match recorded_copy {
                Some(recorded) => recorded.as_deref() != Some(copy),
                None => copy != name,
            };
            let prefix = skill_dir_prefix(&name);
            let recorded_count = recorded.map_or(0, |r| {
                r.keys().filter(|k| k.starts_with(prefix.as_str())).count()
            });
            let wanted = owner_starts
                || renamed
                || recorded_count != files.len()
                || files.iter().any(|file| {
                    let key = stamp_key(file);
                    recorded.and_then(|r| r.get(&key)) != Some(&file.sha256)
                        || stat_copies
                            && owners.iter().any(|&h| {
                                let state = receipt.harnesses.get(h.id());
                                let held = names.holds(state, &domain, &key, &file.sha256);
                                let on_disk = names
                                    .installed_key(&domain, &key)
                                    .as_deref()
                                    .and_then(resolve_key)
                                    .zip(skills_folder(h))
                                    .is_some_and(|((_, rel), base)| join_rel(&base, rel).is_file());
                                !held || !on_disk
                            })
                });
            if wanted {
                out.push((domain.clone(), name));
            }
        }
    }
    out
}

/// The names the selected skills are copied under right now, read from the
/// skills folders and `listing`: what [`apply`] would settle, without its
/// scan. The folder names come from one `read_dir` per skills root; each
/// `SKILL.md` is read for its optional mark only when some name is there
/// twice.
fn skill_names_on_disk(global: &GlobalConfig, listing: &[ServedSkill]) -> SkillNames {
    let engrams = clash::names_in_keys(&engram_copy_keys(listing));
    let decisions = machine_decisions(global);
    let mut roots = Vec::new();
    for (name, entry) in &global.domains {
        if let Some(decision) = decisions.get(name).and_then(|d| d.installing()) {
            let mut skills = resolve_source_roots(name, entry);
            skills.retain(|(kind, _)| *kind == ArtifactType::Skills);
            roots.push((name, decision, skills));
        }
    }
    let shipped: clash::NamesByDomain = roots
        .iter()
        .map(|(name, _, roots)| ((*name).clone(), model::skill_folder_names(roots)))
        .collect();
    if SkillNames::resolve(global, &shipped, &engrams).is_plain() {
        return SkillNames::default(); // no name twice, whatever is selected
    }
    let selected = roots
        .iter()
        .map(|(name, decision, roots)| {
            let names = model::list_artifacts_in(roots)
                .artifacts
                .into_iter()
                .filter(|row| decision.selects(&row.key, row.optional))
                .map(|row| row.name)
                .collect();
            ((*name).clone(), names)
        })
        .collect();
    SkillNames::resolve(global, &selected, &engrams)
}

/// Whether a session start should ask a running daemon for its skill
/// engrams: some harness among `harnesses` writes skill files (is not in
/// `skills_over_mcp`), and some domain provisions something
/// ([`EffectiveDecision::installing`]) or the receipt at `receipt_path`
/// records skill engram copies, which a listing may have to retire.
/// Otherwise the answer could change nothing - except the notice of a
/// domain on its MANIFEST's default that was not told yet: its skill engrams
/// are named there whoever serves them, so it asks even when no harness
/// writes skill files.
pub fn wants_engram_skills(
    global: &GlobalConfig,
    receipt_path: &Path,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
) -> bool {
    if !harnesses.is_empty() && default_untold(global, receipt_path) {
        return true;
    }
    if skill_writers(harnesses, skills_over_mcp).is_empty() {
        return false;
    }
    let decided = global
        .domains
        .values()
        .any(|e| EffectiveDecision::of_machine(e).installing().is_some());
    decided || load(receipt_path).is_ok_and(|r| !r.engram_copies.is_empty())
}

/// Whether some domain of `global` runs on its MANIFEST's default and the
/// receipt does not know its notice yet ([`ProvisionReceipt::default_told`]).
fn default_untold(global: &GlobalConfig, receipt_path: &Path) -> bool {
    let mut defaults = global
        .domains
        .iter()
        .filter(|(_, entry)| EffectiveDecision::of_machine(entry).is_default())
        .peekable();
    if defaults.peek().is_none() {
        return false;
    }
    load(receipt_path).is_ok_and(|r| defaults.any(|(name, _)| !r.default_told.contains(name)))
}

// --- shared manifest and artifact helpers ---------------------------------

/// The decision each domain of `global` runs on for this machine.
fn machine_decisions(global: &GlobalConfig) -> HashMap<String, EffectiveDecision> {
    global
        .domains
        .iter()
        .map(|(name, entry)| (name.clone(), EffectiveDecision::of_machine(entry)))
        .collect()
}

/// Parse `entry`'s `MANIFEST.md` into a [`Manifest`], or `None` when the
/// domain is virtual (no filesystem root) or the file is missing, unreadable
/// or fails to parse - the same never-an-error stance [`resolve_source_roots`]
/// and [`crate::manifest::in_root_artifact_dirs`] take.
fn read_manifest(entry: &DomainEntry) -> Option<Manifest> {
    let root = entry.file_path()?;
    let source = std::fs::read_to_string(root.join("MANIFEST.md")).ok()?;
    let engram = parse_engram(&source).ok()?;
    Some(Manifest::from_engram(&engram, &source))
}

/// Per-[`ArtifactType`] counts of a scanned domain's artifacts, keyed by
/// [`ArtifactType::id`], so "how many artifacts of that kind" is true for
/// every kind: a skill is counted once per skill directory (its distinct
/// first `rel` path segment), never once per file underneath it, while
/// commands, agents and mcps stay plain file counts. A kind with zero
/// artifacts is simply absent from the map, rather than present at zero.
fn count_artifacts(artifacts: &DomainArtifacts) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    let mut skill_dirs: HashSet<&str> = HashSet::new();
    for file in &artifacts.files {
        if file.kind == ArtifactType::Skills {
            if let Some(dir) = file.rel.split('/').next() {
                skill_dirs.insert(dir);
            }
        } else {
            *counts.entry(file.kind.id().to_string()).or_insert(0) += 1;
        }
    }
    if !skill_dirs.is_empty() {
        counts.insert(ArtifactType::Skills.id().to_string(), skill_dirs.len());
    }
    if !artifacts.mcps.is_empty() {
        counts.insert(ArtifactType::Mcps.id().to_string(), artifacts.mcps.len());
    }
    counts
}

/// Undecided domains (`provision` absent) that declare a `Provisioning`
/// section and ship at least one artifact - the domains a caller should
/// surface as awaiting a decision. A virtual domain never appears here: it
/// has no filesystem root to scan, and a decided domain (allowed or denied)
/// is no longer pending anything. Neither does a domain named in
/// `env_domains`: an env-defined domain's `provision` field is reset to
/// `None` on every config read (its decision lives nowhere writable - see
/// [`apply`]'s and [`status`]'s doc comments), so without this exclusion it
/// would surface as awaiting a decision forever even though allow/deny both
/// refuse it outright. Nor does a domain whose MANIFEST sets the default
/// ([`EffectiveDecision::Default`] in `decisions`): nothing waits there.
fn collect_pending(
    global: &GlobalConfig,
    decisions: &HashMap<String, EffectiveDecision>,
    env_domains: &HashSet<&str>,
) -> Vec<PendingDomain> {
    let mut pending = Vec::new();
    for (name, entry) in &global.domains {
        if decisions.get(name).is_some_and(|d| d.decision().is_some())
            || env_domains.contains(name.as_str())
        {
            continue;
        }
        let Some(manifest) = read_manifest(entry) else {
            continue;
        };
        if manifest.provisioning().is_none() {
            continue;
        }
        let roots = resolve_source_roots(name, entry);
        let (artifacts, _scan_notices) = scan_domain(name, &roots);
        if artifacts.files.is_empty() && artifacts.mcps.is_empty() {
            continue;
        }
        pending.push(PendingDomain {
            domain: name.clone(),
            counts: count_artifacts(&artifacts),
        });
    }
    pending
}

/// A cheap fingerprint of `source` as just scanned, or `None` when its
/// metadata cannot be read (already gone, permissions) - the source is left
/// out of the receipt's stamps rather than failing the whole apply over one
/// unreadable file.
fn stamp_source(source: &Path, sha256: &str) -> Option<SourceStamp> {
    let meta = std::fs::metadata(source).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(SourceStamp {
        mtime: mtime as i64,
        size: meta.len(),
        sha256: sha256.to_string(),
    })
}

/// Append `notice` to `notices` unless an identical string was already
/// raised, so a caller's report stays free of repeats while keeping the
/// stable, first-occurrence order every report in this module promises.
fn push_notice(notices: &mut Vec<String>, seen: &mut HashSet<String>, notice: String) {
    if seen.insert(notice.clone()) {
        notices.push(notice);
    }
}

// --- decision filter ----------------------------------------------------------

/// The part of one domain's scan that `decision` installs: every file and MCP
/// whose key [`Provision::selects`], given the artifact's optional mark.
///
/// The filter goes per artifact key, so every file that shares a key goes or
/// stays together: all files of a skill (they all carry the mark of its
/// `SKILL.md`) and an `.md` and `.toml` agent with the same stem (the `.toml`
/// one shares the mark of the `.md` one). `apply`, `status` and the session
/// path all filter through here, so what the session checks for drift is
/// exactly what `apply` installs.
pub fn filter_artifacts(artifacts: &DomainArtifacts, decision: &Provision) -> DomainArtifacts {
    DomainArtifacts {
        domain: artifacts.domain.clone(),
        files: artifacts
            .files
            .iter()
            .filter(|file| decision.selects(&artifact_key(file), file.optional))
            .cloned()
            .collect(),
        mcps: artifacts
            .mcps
            .iter()
            .filter(|mcp| decision.selects(&mcp_key(mcp), mcp.optional))
            .cloned()
            .collect(),
    }
}

/// The receipt's stamp key of a scanned file: `"<kind.id()>/<rel>"`.
fn stamp_key(file: &ArtifactFile) -> String {
    format!("{}/{}", file.kind.id(), file.rel)
}

/// Every artifact key `artifacts` marks optional, files and MCPs together.
fn optional_keys(artifacts: &DomainArtifacts) -> BTreeSet<String> {
    let files = artifacts
        .files
        .iter()
        .filter(|f| f.optional)
        .map(artifact_key);
    let mcps = artifacts.mcps.iter().filter(|m| m.optional).map(mcp_key);
    files.chain(mcps).collect()
}

/// One notice per artifact of `artifacts` that the author made optional
/// since the last apply and that `decision` therefore stops installing.
///
/// A key qualifies only when all of these hold:
/// - it is optional now and was not optional at the last apply (the
///   receipt's `optional` list for the domain);
/// - the decision selects it as a required artifact but not as an optional
///   one, so the mark is what takes it out (under `only` or an `except` name
///   the mark changes nothing);
/// - the last apply installed it from this domain: a harness row records a
///   file of it (or, for an MCP, the server) for the domain. A stamp alone is
///   not enough, since every scanned file is stamped, skipped ones too
///   (an artifact left out by `except` and let in again by `allow` was
///   never installed). A fresh opt-in or a brand-new optional artifact was
///   never installed either, so neither gets a notice.
///
/// The caller writes the new `optional` list afterwards, so the notice fires
/// once.
fn newly_optional_notices(
    artifacts: &DomainArtifacts,
    decision: &Provision,
    receipt: &ProvisionReceipt,
) -> Vec<String> {
    let domain = artifacts.domain.as_str();
    let Some(stamped) = receipt.sources.get(domain) else {
        return Vec::new();
    };
    let mut known: BTreeSet<String> = BTreeSet::new();
    for file in artifacts.files.iter().filter(|f| f.optional) {
        if stamped.files.contains_key(&stamp_key(file)) && installed_from(file, domain, receipt) {
            known.insert(artifact_key(file));
        }
    }
    for mcp in artifacts.mcps.iter().filter(|m| m.optional) {
        let recorded = receipt.harnesses.values().any(|state| {
            state
                .mcps
                .get(&mcp.name)
                .is_some_and(|row| row.domain == domain)
        });
        if recorded {
            known.insert(mcp_key(mcp));
        }
    }
    known
        .into_iter()
        .filter(|key| {
            !stamped.optional.contains(key)
                && decision.selects(key, false)
                && !decision.selects(key, true)
        })
        .map(|key| newly_optional_notice(domain, &key))
        .collect()
}

/// Whether a harness row records `file` as installed from `domain`. Receipt
/// rows are keyed by the harness's own path (Codex flattens commands and
/// renders agents to `.toml`), so the file is projected for each recorded
/// harness and that harness's row looked up. Only called for the few
/// optional files the notice considers.
fn installed_from(file: &ArtifactFile, domain: &str, receipt: &ProvisionReceipt) -> bool {
    receipt.harnesses.iter().any(|(id, state)| {
        let Some(harness) = HarnessKind::from_id(id) else {
            return false;
        };
        let translate::Translated::Emit { rel, .. } = translate::translate_file(harness, file)
        else {
            return false;
        };
        let source = format!("{}/{}", file.kind.id(), rel);
        state
            .files
            .iter()
            .any(|(key, row)| row.domain == domain && row.source_key(key) == source)
    })
}

/// The notice for an artifact the author made optional since the last apply,
/// which the decision no longer installs.
fn newly_optional_notice(domain: &str, key: &str) -> String {
    format!(
        "`{key}` from the `{domain}` domain is now optional, so it is no longer installed - run `crystalline provision take {domain} {key}` to keep it."
    )
}

// --- receipt-key resolution (status only; apply's own reconcile keeps its
// key resolution private to `reconcile.rs`) --------------------------------

/// The [`ArtifactType`] a kind id names, or `None` for an unknown id.
fn kind_from_id(id: &str) -> Option<ArtifactType> {
    [
        ArtifactType::Skills,
        ArtifactType::Commands,
        ArtifactType::Agents,
        ArtifactType::Mcps,
    ]
    .into_iter()
    .find(|k| k.id() == id)
}

/// Split a `"<kind>/<rel>"` receipt key into its kind and key-shaped
/// remainder, gated the same way [`plain_rel_key`] documents: a hostile row
/// resolves to `None` and is skipped before any component of it is ever
/// joined onto a real path.
fn resolve_key(key: &str) -> Option<(ArtifactType, &str)> {
    let (prefix, rel) = key.split_once('/')?;
    let kind = kind_from_id(prefix)?;
    if !plain_rel_key(rel) {
        return None;
    }
    Some((kind, rel))
}

/// How many of `state`'s recorded `skills/` files are on disk in
/// `harness`'s skills folder. A row that does not resolve to a safe path is
/// not counted. For doctor, which tells a person how many provisioned skill
/// files a harness on MCP still has.
pub fn recorded_skill_files_on_disk(harness: HarnessKind, state: &HarnessState) -> usize {
    let Some(base) = skills_folder(harness) else {
        return 0;
    };
    state
        .files
        .keys()
        .filter_map(|key| resolve_key(key))
        .filter(|(kind, rel)| *kind == ArtifactType::Skills && join_rel(&base, rel).is_file())
        .count()
}

/// Join a gated, `/`-separated `rel` onto `base` one plain component at a
/// time, the same shape [`reconcile`]'s own join uses.
fn join_rel(base: &Path, rel: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    for component in rel.split('/') {
        path.push(component);
    }
    path
}

/// How many of `state`'s recorded files differ locally from the receipt's
/// hash (edited) and how many are recorded but no longer on disk (missing).
/// A row this function cannot resolve to a real path - a hostile key, or a
/// kind this harness keeps no base for - is skipped in both counts: there is
/// nothing safe to compare it against.
fn count_edited_and_missing(
    harness: HarnessKind,
    state: &HarnessState,
) -> anyhow::Result<(usize, usize)> {
    let mut edited = 0;
    let mut missing = 0;
    for (key, installed) in &state.files {
        let Some((kind, rel)) = resolve_key(key) else {
            continue;
        };
        let Some(base) = artifact_base(harness, kind)? else {
            continue;
        };
        let target = join_rel(&base, rel);
        match std::fs::read(&target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing += 1,
            Err(_) => {} // unreadable for another reason: nothing safe to compare
            Ok(bytes) => {
                if sha256_hex(&bytes) != installed.sha256 {
                    edited += 1;
                }
            }
        }
    }
    Ok((edited, missing))
}

/// How many of `state`'s recorded rows (files and mcps together) have
/// drifted from `desired` - a row still part of the desired set but whose
/// recorded hash no longer matches what a domain would now provision,
/// meaning its source changed upstream since the last `apply` - and how many
/// are orphaned: recorded but no longer part of `desired` at all, whether
/// because their domain opted out, was removed from the config entirely or
/// its manifest stopped declaring the artifact. Pure over its inputs and
/// read-only in spirit: it never reads the filesystem or a harness's config
/// directory, only compares two already-loaded maps.
fn count_drift_and_orphaned(state: &HarnessState, desired: &DesiredSet) -> (usize, usize) {
    let mut drift = 0;
    let mut orphaned = 0;
    for (key, installed) in &state.files {
        match desired.files.get(key) {
            Some(file) if file.sha256 == installed.sha256 => {}
            Some(_) => drift += 1,
            None => orphaned += 1,
        }
    }
    for (name, installed) in &state.mcps {
        match desired.mcps.get(name) {
            Some(mcp) if mcp.sha256 == installed.sha256 => {}
            Some(_) => drift += 1,
            None => orphaned += 1,
        }
    }
    (drift, orphaned)
}

// --- any_domain_declares ---------------------------------------------------

/// Whether any registered file domain's MANIFEST declares a `Provisioning`
/// section. Reads and parses each file domain's MANIFEST only, never scans an
/// artifact folder, so a caller can call this on every prompt or tool listing
/// without its cost creeping up as a domain's provisioned artifacts grow. A
/// virtual domain never declares (no filesystem root); a missing or
/// unreadable MANIFEST reads as `false` for that domain, the same
/// never-an-error stance the rest of this module takes.
pub fn any_domain_declares(global: &GlobalConfig) -> bool {
    global.domains.values().any(domain_declares)
}

/// Whether `entry`'s MANIFEST declares a `Provisioning` section, read the way
/// [`any_domain_declares`] reads each domain: the MANIFEST only, `false` for
/// a virtual domain and for a missing or unreadable file. For a caller that
/// must weigh each domain on its own, such as one that skips the domains a
/// reader may not see.
pub fn domain_declares(entry: &DomainEntry) -> bool {
    read_manifest(entry).is_some_and(|m| m.provisioning().is_some())
}

// --- apply ------------------------------------------------------------------

/// The names the skills of one run are copied under: `selected` are the
/// folder artifacts the decisions select. Without a listing the skill
/// engrams are the ones the receipt marks as copied, since their copies stay,
/// so a folder skill that clashes with one keeps its name.
fn settle_skill_names(
    global: &GlobalConfig,
    selected: &[DomainArtifacts],
    engram_skills: &EngramSkills,
    receipt: &ProvisionReceipt,
) -> SkillNames {
    SkillNames::resolve(
        global,
        &clash::names_in_artifacts(selected),
        &engram_names(engram_skills, receipt),
    )
}

/// The skill engrams a run knows of, by domain: the listing's, or without one
/// those the receipt marks as copied.
fn engram_names(engram_skills: &EngramSkills, receipt: &ProvisionReceipt) -> clash::NamesByDomain {
    match engram_skills {
        EngramSkills::Known(listing) => clash::names_in_keys(&engram_copy_keys(listing)),
        EngramSkills::Unknown => clash::names_in_keys(&receipt.engram_copies),
    }
}

/// One undecided domain awaiting a provisioning decision, with the counts a
/// caller can show alongside the prompt: how many artifacts of each kind it
/// ships.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDomain {
    /// The domain's name.
    pub domain: String,
    /// [`ArtifactType::id`] to how many artifacts of that kind the domain
    /// ships.
    pub counts: BTreeMap<String, usize>,
}

/// The result of one [`apply`] run: what happened per harness, every
/// user-facing notice raised along the way and every undecided domain still
/// awaiting a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// Each requested harness, in the order given, with the actions taken
    /// reconciling it. A harness whose own reconcile errored out gets an
    /// empty action list; the failure is recorded as a notice instead.
    /// After them comes each departed harness whose stranded skills were
    /// retired (see [`StrandedSkills`]), with those removals.
    pub harnesses: Vec<(HarnessKind, Vec<ArtifactAction>)>,
    /// Every scan, collision, skip, mcp and gate notice raised, deduplicated
    /// and in the stable order they were first raised.
    pub notices: Vec<String>,
    /// Undecided domains that declare a `Provisioning` section and ship at
    /// least one artifact, awaiting a decision.
    pub pending: Vec<PendingDomain>,
}

/// Reconcile every opted-in domain's declared artifacts into `harnesses`,
/// updating the receipt at `receipt_path` to match.
///
/// Opted-in domains (a decision that [`Provision::includes_any`], the
/// person's own or the default the domain's MANIFEST sets, see
/// [`EffectiveDecision`]) are scanned
/// in `global`'s own declaration order - the collision-precedence contract
/// [`desired_set`] documents. Each scan goes through [`filter_artifacts`]
/// before it reaches the desired sets, so an artifact the decision leaves out
/// is retired like a denied domain's: deleted when clean, kept as a `.bak`
/// when edited, an MCP deregistered. An artifact the author made optional
/// since the last apply raises one notice when that takes it out (see
/// [`DomainSources::optional`]). A virtual domain ships no folder artifacts
/// (its MANIFEST lives in the database, unreadable from here), only skill
/// engrams (`engram_skills` below), so an opted-in virtual domain with none
/// produces one notice and contributes nothing to any harness. When
/// `harnesses` is empty and at least one domain is opted in, `apply` stops
/// after that notice (plus a suggestion to install a harness first) and
/// writes nothing at all: there is nowhere yet to provision into. Source
/// stamps from an earlier real apply survive that early return, so a caller
/// building a change prefilter on `sources` must also check the receipt's
/// `harnesses` map for membership - stamps alone never prove a harness is
/// up to date.
///
/// The receipt is loaded once, updated per harness, then saved once at the
/// end alongside a fresh set of source stamps for every opted-in domain (a
/// domain no longer opted in loses its stamps entirely). The stamps cover
/// every scanned file, also those the decision leaves out, and sit beside the
/// decision's fingerprint and the domain's optional keys. A receipt that
/// cannot be read back is treated as empty, with a notice, rather than
/// failing the run outright - the receipt is disposable derived state, the
/// same philosophy as the search index. A single harness's own reconcile
/// erroring degrades to a notice and the run continues with the rest; the
/// only error this function returns is a failure to save the receipt itself.
///
/// `env_domains` names every env-defined domain (an `EnvOverlay`'s own
/// domain names, in the `crystalline-service` crate this module cannot
/// depend on) so `ApplyReport::pending` never lists one: its `provision`
/// field always reads back `None` no matter what was decided, since the
/// overlay re-inserts a fresh entry on every effective-config recompute, so
/// without the exclusion it would nag forever about a decision that can
/// never be recorded. Pass an empty set from a caller with no overlay to
/// apply.
///
/// `skills_over_mcp` names the harnesses that read skills over MCP
/// ([`harnesses_with_mcp_skills`]): each keeps its commands, agents and MCP
/// servers, but its skills leave its desired set, so a skill file it holds is
/// retired (a clean copy removed, an edited one kept as `.bak`) and the
/// shared-folder hand-over goes on without it. Every caller passes it, or an
/// apply copies the skills back. When that harness's own reconcile fails, its
/// skill files stay and its delivery is not recorded, so the next session
/// start tries again; a harness it covered (Cursor under Claude Code) is a
/// writer already and writes its own copy in the same run, so it sees each
/// skill twice until the retry succeeds.
///
/// `engram_skills` are the skill engrams to copy next to the folder skills.
/// [`EngramSkills::Known`] joins each one to its domain's artifacts (a
/// virtual domain included) and reconciles them like any skill: a skill that
/// left the listing is retired, a skill engram wins a name it shares with a
/// folder skill of its domain. A file listed by its digest alone is never
/// written ([`DesiredPayload::Unfetched`]). With [`EngramSkills::Unknown`]
/// every recorded skill engram copy of a harness that reads skills from disk
/// stays exactly as it is, rows included, and when there is one the report
/// says so ([`ENGRAM_SKILLS_UNKNOWN_NOTICE`]).
///
/// The first time a domain's default installs something here, one notice
/// names what arrives and how to opt out. The receipt remembers it
/// ([`ProvisionReceipt::default_told`]), so it comes once, until the default
/// ends and what it brought is gone: a MANIFEST that allows again is told
/// again.
pub fn apply(
    global: &GlobalConfig,
    receipt_path: &Path,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
    engram_skills: &EngramSkills,
    mcp: &mut dyn McpRunner,
    env_domains: &HashSet<&str>,
) -> anyhow::Result<ApplyReport> {
    apply_holding(
        global,
        receipt_path,
        harnesses,
        skills_over_mcp,
        engram_skills,
        mcp,
        env_domains,
        &HashSet::new(),
    )
}

/// [`apply`] that keeps everything installed for the `held` domains as it
/// is, files, MCP servers, stamps and skill names: a domain from a connected
/// server whose bundle this machine cannot use right now (none fetched yet,
/// or one that failed its check) is neither installed nor removed. Its rows
/// leave the receipt in memory for the reconcile and come back before the
/// one save, so a stripped receipt is never written. A key or a skill folder
/// a held row holds is left out of every harness's desired set, so no other
/// domain's artifact, renamed or not, takes its place. With no held domain
/// this is [`apply`].
#[allow(clippy::too_many_arguments)]
pub fn apply_holding(
    global: &GlobalConfig,
    receipt_path: &Path,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
    engram_skills: &EngramSkills,
    mcp: &mut dyn McpRunner,
    env_domains: &HashSet<&str>,
    held: &HashSet<String>,
) -> anyhow::Result<ApplyReport> {
    let mut notices = Vec::new();
    let mut seen = HashSet::new();

    let mut receipt = match load(receipt_path) {
        Ok(receipt) => receipt,
        Err(_) => {
            push_notice(
                &mut notices,
                &mut seen,
                format!(
                    "`{}` could not be read as a provisioning memory file and has been rebuilt from empty.",
                    receipt_path.display()
                ),
            );
            ProvisionReceipt::default()
        }
    };

    let writers = skill_writers(harnesses, skills_over_mcp);
    hand_over_skills(&mut receipt, &writers);
    // Held in memory only, and back before the save below.
    let held_rows = take_held(&mut receipt, held);
    let listing: &[ServedSkill] = match engram_skills {
        EngramSkills::Known(listing) => listing,
        EngramSkills::Unknown => &[],
    };

    let mut any_opted_in = false;
    // Each included domain's whole scan with its decision: the stamps, the
    // fingerprint and the optional list come from these, and the filtered
    // copy below feeds the desired sets.
    let mut domain_artifacts: Vec<(DomainArtifacts, &Provision)> = Vec::new();
    let decisions = machine_decisions(global);
    for (name, entry) in &global.domains {
        let Some(effective) = decisions.get(name) else {
            continue;
        };
        let Some(decision) = effective.installing() else {
            continue;
        };
        // A default alone asks nobody to install a harness: the person
        // decided nothing.
        any_opted_in |= !effective.is_default();
        if entry.is_virtual() {
            // Its skill engrams are all it can provision.
            let ships_engrams = match engram_skills {
                EngramSkills::Known(listing) => listing
                    .iter()
                    .any(|s| engram_domain(s) == Some(name.as_str())),
                EngramSkills::Unknown => receipt.engram_copies.contains_key(name),
            };
            if ships_engrams {
                continue;
            }
            push_notice(
                &mut notices,
                &mut seen,
                format!(
                    "the `{name}` domain is virtual, so it has no files to provision - skipping it."
                ),
            );
            continue;
        }
        let roots = resolve_source_roots(name, entry);
        let (artifacts, scan_notices) = scan_domain(name, &roots);
        for notice in scan_notices {
            push_notice(&mut notices, &mut seen, notice);
        }
        domain_artifacts.push((artifacts, decision));
    }
    let selected: Vec<DomainArtifacts> = domain_artifacts
        .iter()
        .map(|(artifacts, decision)| filter_artifacts(artifacts, decision))
        .collect();
    let names = settle_skill_names(global, &selected, engram_skills, &receipt);
    let selected = with_engram_files(global, selected, listing, &mut notices, &mut seen);

    // Display order only: the reconcile above and below keeps the config's
    // declaration order for its collision precedence.
    let mut pending = collect_pending(global, &decisions, env_domains);
    pending.sort_by_cached_key(|p| (p.domain.to_lowercase(), p.domain.clone()));

    if harnesses.is_empty() {
        if any_opted_in {
            push_notice(
                &mut notices,
                &mut seen,
                "no harness is installed yet, so there is nowhere to provision into - run `crystalline install <harness>` first, for example `crystalline install claude-code`.".to_string(),
            );
        }
        return Ok(ApplyReport {
            harnesses: Vec::new(),
            notices,
            pending,
        });
    }

    // Read before any harness reconciles: the reconcile below drops the MCP
    // rows of a server that just became optional.
    for (artifacts, decision) in &domain_artifacts {
        for notice in newly_optional_notices(artifacts, decision, &receipt) {
            push_notice(&mut notices, &mut seen, notice);
        }
    }

    // Said once per domain, and only where something arrives: a domain that
    // ships nothing yet is told about when it does.
    for artifacts in &selected {
        let domain = artifacts.domain.as_str();
        if !decisions.get(domain).is_some_and(|d| d.is_default())
            || receipt.default_told.contains(domain)
        {
            continue;
        }
        if let Some(notice) = default_notice(artifacts, env_domains.contains(domain)) {
            push_notice(&mut notices, &mut seen, notice);
            receipt.default_told.insert(domain.to_string());
        }
    }

    // Only now: everything above speaks of the skills by their own names.
    let owners = skill_folder_owners(&writers);
    if !owners.is_empty() {
        for notice in &names.notices {
            push_notice(&mut notices, &mut seen, notice.clone());
        }
    }
    let selected = names.place(selected, &receipt);

    // Without a listing, every skill engram copy stays as it is: its rows
    // leave the receipt for the reconcile and come back after it.
    let kept = match engram_skills {
        EngramSkills::Known(_) => BTreeMap::new(),
        EngramSkills::Unknown => take_engram_rows(&mut receipt, skills_over_mcp),
    };
    if !kept.is_empty() {
        push_notice(
            &mut notices,
            &mut seen,
            ENGRAM_SKILLS_UNKNOWN_NOTICE.to_string(),
        );
    }

    let mut harness_results = Vec::new();
    for &harness in harnesses {
        let (desired, ds_notices) = desired_set(harness, &selected);
        let desired = match kept.get(harness.id()) {
            Some(rows) => without_kept_skills(desired, rows),
            None => desired,
        };
        let desired = without_held(desired, &held_rows, harness.id());
        for notice in ds_notices {
            push_notice(&mut notices, &mut seen, notice);
        }

        let state = receipt
            .harnesses
            .entry(harness.id().to_string())
            .or_default();
        let over_mcp = skills_over_mcp.contains(&harness);
        // A harness that reads skills over MCP reconciles everything but its
        // skills, so its skill rows retire like a dropped artifact. The
        // delivery is recorded only once the reconcile went through, so a
        // failed one is tried again at the next session start.
        let mut desired = if over_mcp {
            without_skills(desired)
        } else {
            desired
        };
        // A harness whose skills folder another installed harness owns
        // reconciles nothing of its own. Rows in the owner's folder were
        // handed over above; what is left is a copy in a folder nobody else
        // writes (Cursor under Claude Code), retired like a dropped
        // artifact before the records go.
        if !over_mcp && skills_owner(harness, &writers).is_some() {
            let actions = retire_skills_rows(harness, state, &mut notices, &mut seen);
            state.skills_over_mcp = false;
            harness_results.push((harness, actions));
            continue;
        }
        let waiting = if over_mcp {
            BTreeMap::new()
        } else {
            take_waiting_rows(state, listing, &names, &mut desired)
        };
        let mut actions =
            clear_changed_skill_folders(harness, state, &mut desired, &mut notices, &mut seen);
        let reconciled = reconcile_harness(harness, &desired, state, mcp);
        state.files.extend(waiting);
        match reconciled {
            Ok((reconcile_actions, rec_notices)) => {
                actions.extend(reconcile_actions);
                state.skills_over_mcp = over_mcp;
                for notice in rec_notices {
                    push_notice(&mut notices, &mut seen, notice);
                }
                harness_results.push((harness, actions));
            }
            Err(e) => {
                push_notice(
                    &mut notices,
                    &mut seen,
                    format!(
                        "could not reconcile {} ({e}) - its artifacts were left as they were.",
                        harness.display_name()
                    ),
                );
                harness_results.push((harness, actions));
            }
        }
    }

    // A departed harness's skills in a folder an installed one still reads
    // and nobody writes: retired like a dropped artifact, so a deny reaches
    // them, while the reader gets its own copy in its own folder above.
    for stranded in stranded_skills(&receipt, harnesses, &writers) {
        let Some(state) = receipt.harnesses.get_mut(stranded.harness.id()) else {
            continue;
        };
        let actions = retire_skills_rows(stranded.harness, state, &mut notices, &mut seen);
        if state.files.is_empty() && state.mcps.is_empty() {
            receipt.harnesses.remove(stranded.harness.id());
        }
        harness_results.push((stranded.harness, actions));
    }

    for (id, rows) in kept {
        receipt.harnesses.entry(id).or_default().files.extend(rows);
    }
    restore_held_rows(&mut receipt, held_rows.files, held_rows.mcps);
    if let EngramSkills::Known(listing) = engram_skills {
        receipt.engram_skills = settled_engram_digests(listing, &receipt, &names, &owners);
        receipt.engram_copies = engram_copy_keys(listing);
    } else {
        receipt.engram_skills = still_held_engram_digests(&receipt, &names, &owners);
    }
    receipt.skill_names = names.copies;
    receipt.skill_names.extend(held_rows.skill_names);

    // Every scanned file is stamped, also those the decision leaves out: the
    // session walk does not know the decision (see `DomainSources`).
    let mut sources = BTreeMap::new();
    for (artifacts, decision) in &domain_artifacts {
        let mut files = BTreeMap::new();
        for file in &artifacts.files {
            if let Some(stamp) = stamp_source(&file.source, &file.sha256) {
                files.insert(stamp_key(file), stamp);
            }
        }
        sources.insert(
            artifacts.domain.clone(),
            DomainSources {
                files,
                decision: decision.fingerprint(),
                optional: optional_keys(artifacts).into_iter().collect(),
            },
        );
    }
    receipt.sources = sources;
    receipt.sources.extend(held_rows.sources);

    // A default that ended is forgotten once nothing of it is left here, so
    // the next one does not install in silence.
    let held = domains_held(&receipt);
    receipt.default_told.retain(|domain| {
        held.contains(domain) || decisions.get(domain).is_some_and(|d| d.is_default())
    });

    save(receipt_path, &receipt)?;

    Ok(ApplyReport {
        harnesses: harness_results,
        notices,
        pending,
    })
}

// --- status -------------------------------------------------------------

/// Where a domain sits in the status listing: allowed (with `only` and the
/// domains on their MANIFEST's default among them), undecided and denied
/// domains that declare provisioning first, then the domains that declare
/// none, then the virtual ones. Within a group the listing goes by name,
/// case-insensitively, the same comparison `list_domains` uses.
fn status_group(d: &DomainStatus) -> u8 {
    if d.is_virtual {
        return 4;
    }
    if !d.declares {
        return 3;
    }
    match d.decision {
        Decision::Allowed | Decision::Only | Decision::Default => 0,
        Decision::Undecided => 1,
        Decision::Denied => 2,
    }
}

/// Which side of a provisioning decision a domain is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// `provision: true`, or an `except`/`also` map - everything the domain
    /// ships is provisioned, apart from the names left out and the optional
    /// artifacts not taken.
    Allowed,
    /// `provision: {only: [...]}` - only the named artifacts are provisioned.
    Only,
    /// `provision: false` - this domain's artifacts are never provisioned.
    Denied,
    /// `provision` absent, and the domain's MANIFEST says
    /// `provisioning: allow` - everything but the optional artifacts is
    /// provisioned until the person decides.
    Default,
    /// `provision` absent - awaiting a decision.
    Undecided,
}

impl Decision {
    /// The status word for the decision a domain runs on.
    fn of(effective: &EffectiveDecision) -> Decision {
        match effective {
            EffectiveDecision::Person(Provision::All { .. }) => Decision::Allowed,
            EffectiveDecision::Person(Provision::Only(_)) => Decision::Only,
            EffectiveDecision::Person(Provision::Deny) => Decision::Denied,
            EffectiveDecision::Default => Decision::Default,
            EffectiveDecision::Undecided => Decision::Undecided,
        }
    }
}

/// One domain's provisioning status: its decision, whether it declares a
/// `Provisioning` section, what it would ship and any bullets that failed to
/// parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainStatus {
    /// The domain's name.
    pub domain: String,
    /// Whether this is a virtual domain (database-backed, nothing to scan).
    pub is_virtual: bool,
    /// This domain's own decision.
    pub decision: Decision,
    /// Whether the MANIFEST carries a `Provisioning` section at all.
    pub declares: bool,
    /// [`ArtifactType::id`] to how many artifacts of that kind the domain
    /// ships. Empty for a virtual domain, which has nothing to scan.
    pub counts: BTreeMap<String, usize>,
    /// How many `Provisioning` bullets failed to parse into a declaration.
    pub parse_problems: usize,
    /// The lists of the decision, `None` for plain `true`, `false`, the
    /// MANIFEST's default and undecided.
    pub selection: Option<Provision>,
    /// Every artifact the domain ships, one row per key in kind order and
    /// then by key, with whether this machine's decision installs it. Empty
    /// for a virtual domain and a domain that declares no provisioning.
    pub artifacts: Vec<ArtifactState>,
    /// Names in the decision's lists the domain does not ship now. Only for
    /// kinds whose root exists on disk: a missing root makes no name stale.
    pub stale: Vec<String>,
    /// Names in the decision's lists that are not `<kind>/<name>`.
    pub malformed: Vec<String>,
}

/// One artifact a domain ships, as [`DomainStatus::artifacts`] lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactState {
    /// The provisioning key, `<kind>/<name>`.
    pub key: String,
    /// The artifact's kind.
    pub kind: ArtifactType,
    /// The key without its `<kind>/` prefix.
    pub name: String,
    /// Whether the author marked it `metadata: { provision: optional }`.
    pub optional: bool,
    /// Whether this machine's decision selects it. This is not whether every
    /// harness installs it (a harness may have no surface for the kind); the
    /// harness rows say what is installed. Always `false` for an undecided or
    /// denied domain.
    pub on: bool,
}

/// One harness's provisioning status, read straight from the receipt and a
/// live comparison against the filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessStatus {
    /// Which harness this status describes.
    pub harness: HarnessKind,
    /// How many files the receipt records as installed for this harness.
    pub installed_files: usize,
    /// How many MCP servers the receipt records as installed for this
    /// harness.
    pub installed_mcps: usize,
    /// How many installed files differ locally from the receipt's hash - a
    /// user's own edit since the last apply.
    pub edited: usize,
    /// How many installed files the receipt records but that are no longer
    /// on disk.
    pub missing: usize,
    /// How many recorded rows (files and mcps together) have drifted: their
    /// domain now ships different bytes than what the receipt last
    /// recorded, so the next `apply` would update them. Compared against
    /// the harness's current desired set - projected fresh from every
    /// opted-in domain's live scan - never against the filesystem, so this
    /// never touches a harness's config directory.
    pub drift: usize,
    /// How many recorded rows (files and mcps together) are orphaned:
    /// recorded but no longer part of the harness's current desired set,
    /// whether their domain opted out, was removed from the config entirely
    /// or its manifest stopped declaring the artifact. The next `apply`
    /// retires them.
    pub orphaned: usize,
    /// The harness that owns the skills folder this one shares or reads,
    /// when another installed harness does. Such a harness provisions
    /// nothing of its own, so every count above is zero and drift, orphans
    /// and edits are reported once, under the owner.
    pub covered_by: Option<HarnessKind>,
    /// Whether this harness reads skills over MCP, so its skills are left
    /// out: its counts cover commands, agents and MCP servers only.
    pub skills_over_mcp: bool,
}

/// A read-only snapshot of every domain's provisioning decision and every
/// requested harness's installed state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReport {
    /// Every registered domain: allowed, undecided and denied domains that
    /// declare provisioning, then those that declare none, then virtual
    /// domains, each group by name (case-insensitive, exact name as the
    /// tie-break). `pending` and `virtual_with_decision` go by the same name
    /// key.
    pub domains: Vec<DomainStatus>,
    /// Every requested harness, in the order given.
    pub harnesses: Vec<HarnessStatus>,
    /// Departed harnesses' skills an installed harness still reads and the
    /// next `apply` retires.
    pub stranded: Vec<StrandedSkills>,
    /// Undecided domains that declare a `Provisioning` section and ship at
    /// least one artifact, awaiting a decision.
    pub pending: Vec<PendingDomain>,
    /// Virtual domains that carry a decision (`provision` is not absent). A
    /// virtual domain has no folder to provision, so only its skill engrams
    /// follow the decision (served over MCP, copied by [`apply`] through a
    /// running daemon).
    pub virtual_with_decision: Vec<String>,
}

/// A read-only snapshot: every domain's provisioning decision and declared
/// artifact counts, and every requested harness's installed, edited and
/// missing counts read from the receipt. Scans the filesystem to compare
/// against the receipt but never writes anything - not the receipt, not a
/// harness's config directory.
///
/// `env_domains` carries the same exclusion [`apply`]'s doc comment
/// documents: every env-defined domain name, so none of them ever appears in
/// `StatusReport::pending`. Pass an empty set from a caller with no overlay
/// to apply. `skills_over_mcp` is [`apply`]'s: a harness in it is counted
/// against its desired set without skills. `engram_skills` is [`apply`]'s
/// too: a known listing joins the desired sets, and without one every
/// recorded skill engram copy counts as current (an apply would keep it).
pub fn status(
    global: &GlobalConfig,
    receipt_path: &Path,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
    engram_skills: &EngramSkills,
    env_domains: &HashSet<&str>,
) -> anyhow::Result<StatusReport> {
    status_among(
        global,
        &machine_decisions(global),
        receipt_path,
        harnesses,
        skills_over_mcp,
        engram_skills,
        env_domains,
    )
}

/// [`status`] for a holder whose decisions are not the ones in `global`: an
/// account on a shared server, or a caller nobody decides for. `decisions`
/// holds the decision each domain runs on for that holder, the defaults
/// resolved; a domain missing from it is undecided, whatever its MANIFEST
/// says, and the `provision` values in `global` are not read.
pub fn status_among(
    global: &GlobalConfig,
    decisions: &HashMap<String, EffectiveDecision>,
    receipt_path: &Path,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
    engram_skills: &EngramSkills,
    env_domains: &HashSet<&str>,
) -> anyhow::Result<StatusReport> {
    let mut receipt = load(receipt_path).unwrap_or_default();
    let writers = skill_writers(harnesses, skills_over_mcp);
    // Read as `apply` would leave it, without writing: the records of a
    // folder already belong to its owner.
    hand_over_skills(&mut receipt, &writers);

    let mut domains = Vec::new();
    let mut virtual_with_decision = Vec::new();
    // Every opted-in file domain's fresh scan, collected alongside `domains`
    // so the harness loop below can project each harness's current desired
    // set without a second pass over the config - the same `global.domains`
    // declaration order `apply`'s own collision-precedence contract relies
    // on.
    let mut opted_artifacts: Vec<DomainArtifacts> = Vec::new();
    for (name, entry) in &global.domains {
        let effective = decisions.get(name).cloned().unwrap_or_default();
        let decision = Decision::of(&effective);
        if entry.is_virtual() {
            if effective.decision().is_some() {
                virtual_with_decision.push(name.clone());
            }
            domains.push(DomainStatus {
                domain: name.clone(),
                is_virtual: true,
                decision,
                declares: false,
                counts: BTreeMap::new(),
                parse_problems: 0,
                selection: selection_of(&effective),
                artifacts: Vec::new(),
                stale: Vec::new(),
                malformed: Vec::new(),
            });
            continue;
        }

        let manifest = read_manifest(entry);
        let section = manifest.as_ref().and_then(|m| m.provisioning());
        let declares = section.is_some();
        let parse_problems = section.map(|s| s.problems.len()).unwrap_or(0);
        let roots = resolve_source_roots(name, entry);
        let (artifacts, _scan_notices) = scan_domain(name, &roots);
        let (rows, stale, malformed) = if declares {
            let rows = artifact_states(&artifacts, effective.decision());
            let (stale, malformed) =
                stale_and_malformed(effective.decision(), &rows, &model::present_kinds(&roots));
            (rows, stale, malformed)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        domains.push(DomainStatus {
            domain: name.clone(),
            is_virtual: false,
            decision,
            declares,
            counts: count_artifacts(&artifacts),
            parse_problems,
            selection: selection_of(&effective),
            artifacts: rows,
            stale,
            malformed,
        });
        // Drift and orphans are counted against what `apply` would install:
        // the decision's part of the scan, not the whole of it.
        if let Some(provision) = effective.installing() {
            opted_artifacts.push(filter_artifacts(&artifacts, provision));
        }
    }

    let names = settle_skill_names(global, &opted_artifacts, engram_skills, &receipt);
    let opted_artifacts = match engram_skills {
        EngramSkills::Known(listing) => with_engram_files(
            global,
            opted_artifacts,
            listing,
            &mut Vec::new(),
            &mut HashSet::new(),
        ),
        EngramSkills::Unknown => opted_artifacts,
    };
    let opted_artifacts = names.place(opted_artifacts, &receipt);

    let mut harness_statuses = Vec::new();
    for &harness in harnesses {
        let over_mcp = skills_over_mcp.contains(&harness);
        if let Some(owner) = skills_owner(harness, &writers).filter(|_| !over_mcp) {
            harness_statuses.push(HarnessStatus {
                harness,
                installed_files: 0,
                installed_mcps: 0,
                edited: 0,
                missing: 0,
                drift: 0,
                orphaned: 0,
                covered_by: Some(owner),
                skills_over_mcp: false,
            });
            continue;
        }
        let empty = HarnessState::default();
        let state = receipt.harnesses.get(harness.id()).unwrap_or(&empty);
        let (edited, missing) = count_edited_and_missing(harness, state)?;
        let (desired, _notices) = desired_set(harness, &opted_artifacts);
        let mut desired = if over_mcp {
            without_skills(desired)
        } else {
            desired
        };
        // What an apply without a listing does: keep each skill engram copy.
        if *engram_skills == EngramSkills::Unknown && !over_mcp {
            let kept = kept_engram_rows(state, &receipt.engram_copies);
            desired = without_kept_skills(desired, &kept);
            for (key, row) in kept {
                desired.files.insert(
                    key,
                    DesiredFile {
                        domain: row.domain,
                        payload: DesiredPayload::Unfetched,
                        sha256: row.sha256,
                        executable: false,
                        renamed_from: row.source,
                    },
                );
            }
        }
        let (drift, orphaned) = count_drift_and_orphaned(state, &desired);
        harness_statuses.push(HarnessStatus {
            harness,
            installed_files: state.files.len(),
            installed_mcps: state.mcps.len(),
            edited,
            missing,
            drift,
            orphaned,
            covered_by: None,
            skills_over_mcp: over_mcp,
        });
    }

    let mut pending = collect_pending(global, decisions, env_domains);

    // The loop above walked the config's declaration order on purpose (it
    // feeds `opted_artifacts`); only the finished lists are put in the
    // reading order, so the report reads the same on every run.
    domains.sort_by_cached_key(|d| (status_group(d), d.domain.to_lowercase(), d.domain.clone()));
    pending.sort_by_cached_key(|p| (p.domain.to_lowercase(), p.domain.clone()));
    virtual_with_decision.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));

    Ok(StatusReport {
        domains,
        harnesses: harness_statuses,
        stranded: stranded_skills(&receipt, harnesses, &writers),
        pending,
        virtual_with_decision,
    })
}

/// The decision's lists for [`DomainStatus::selection`]: the decision when
/// it is a map, `None` for plain `true`, `false`, the MANIFEST's default and
/// undecided.
fn selection_of(effective: &EffectiveDecision) -> Option<Provision> {
    effective.decision().filter(|p| !p.is_plain_bool()).cloned()
}

/// One row per artifact key of a full (unfiltered) scan, in kind order and
/// then by key, with whether `decision` selects it.
///
/// Every file of a key shares one row: all files of a skill, and an `.md`
/// and `.toml` agent with the same stem (the row is optional when any of its
/// files is). Two MCP configs naming the same server give one row, the first
/// in scan order, as [`list_artifacts`] does.
fn artifact_states(
    artifacts: &DomainArtifacts,
    decision: Option<&Provision>,
) -> Vec<ArtifactState> {
    let mut rows: BTreeMap<(u8, String), (ArtifactType, bool)> = BTreeMap::new();
    for file in &artifacts.files {
        let slot = rows
            .entry((model::kind_order(file.kind), artifact_key(file)))
            .or_insert((file.kind, false));
        slot.1 |= file.optional;
    }
    for mcp in &artifacts.mcps {
        rows.entry((model::kind_order(ArtifactType::Mcps), mcp_key(mcp)))
            .or_insert((ArtifactType::Mcps, mcp.optional));
    }
    rows.into_iter()
        .map(|((_, key), (kind, optional))| {
            let name = key
                .split_once('/')
                .map_or(key.as_str(), |(_, name)| name)
                .to_string();
            let on = decision.is_some_and(|d| d.selects(&key, optional));
            ArtifactState {
                key,
                kind,
                name,
                optional,
                on,
            }
        })
        .collect()
}

/// Take the `skills/` names out of each domain's `stale` list in `report`,
/// for a caller that reads no index. A decision may name a skill engram,
/// which lives in the index and not in a skills folder, so the folder scan
/// alone cannot tell a skill engram from a skill that is gone. Saying
/// nothing is better than advising to drop a skill that is served.
///
/// One case is known without the index: a skill the provisioning receipt at
/// `receipt_path` records as installed for that domain came from a folder
/// (a skill engram is served, never installed), so it stays stale. A folder
/// skill that was taken but never installed is not caught. A caller with an
/// engine takes out only the skill engrams it finds.
pub fn without_stale_skill_names(report: &mut StatusReport, receipt_path: &Path) {
    let receipt = load(receipt_path).unwrap_or_default();
    let installed = |domain: &str, name: &str| {
        let mut folder = name.to_string();
        folder.push('/');
        receipt.harnesses.values().any(|state| {
            state.files.iter().any(|(key, file)| {
                file.domain == domain && file.source_key(key).starts_with(&folder)
            })
        })
    };
    for status in &mut report.domains {
        let domain = status.domain.clone();
        status
            .stale
            .retain(|name| !is_skills_key(name) || installed(&domain, name));
    }
}

/// The names in `decision`'s lists that are stale (well formed, of a kind
/// whose root exists on disk, but not shipped now) and those that are
/// malformed (not `<kind>/<name>`), each in list order without repeats.
fn stale_and_malformed(
    decision: Option<&Provision>,
    rows: &[ArtifactState],
    present: &[ArtifactType],
) -> (Vec<String>, Vec<String>) {
    let mut stale = Vec::new();
    let mut malformed = Vec::new();
    let Some(decision) = decision else {
        return (stale, malformed);
    };
    let mut seen = HashSet::new();
    for name in decision.names() {
        if !seen.insert(name) {
            continue;
        }
        match parse_artifact_key(name) {
            None => malformed.push(name.to_string()),
            Some((kind, _)) => {
                if present.contains(&kind) && !rows.iter().any(|row| row.key == name) {
                    stale.push(name.to_string());
                }
            }
        }
    }
    (stale, malformed)
}

// --- session-start notices --------------------------------------------------

/// The provisioning notices for one session start, appended after the routing
/// prompt body and never altering it.
///
/// This runs inside the `crystalline prompt system` hook path, so it lives
/// under the same contracts [`crate::prompt`] documents: it must stay fast
/// (the prompt's under-50ms budget for 30 domains, see `prompt.rs`'s latency
/// notes) and never let a stumble reach the routing prompt. Every internal
/// failure - an unreadable receipt, an apply that cannot save - degrades to at
/// most one advisory line; nothing here returns an error or panics.
///
/// It does two jobs, in this order in the returned list:
/// 1. Reconcile opted-in domains' FILE artifacts against whatever changed at
///    their sources, and note MCP changes without touching them. Registering
///    an MCP server shells out to a harness CLI, which a hook must never do, so
///    the reconcile runs with a [`DeferringMcpRunner`]: file rows install now
///    while MCP rows defer to an explicit `crystalline provision` run and
///    surface as a single line.
/// 2. Name every undecided domain that ships artifacts, so the agent can raise
///    the decision with the user and apply it with the `provision` tool.
///
/// Determinism: domains are visited in the config's own registered order and
/// every line is built from stable inputs, so an unchanged workspace renders
/// the same lines run to run - the discipline `prompt.rs` documents for the
/// body, extended to the notices that trail it.
///
/// Latency: the fast path (nothing changed) reads the receipt once and stats
/// each opted-in domain's source files without hashing them, comparing mtime
/// and size against the receipt's stamps. Hashing only happens once a change
/// is already suspected, inside `apply`. A domain's MCP configs - always few
/// and small - are the one exception: they carry no source stamp, so they are
/// rescanned each run to tell a real MCP change from a steady one.
///
/// `env_domains` carries the same exclusion [`apply`]'s doc comment
/// documents: every env-defined domain name, so none of them ever nags the
/// pending block for a decision it can never record. Pass an empty set from
/// a caller with no overlay to apply.
///
/// `skills_over_mcp` is [`apply`]'s: this session's delivery. A harness whose
/// delivery differs from the one the receipt recorded runs a reconcile even
/// when no source moved.
///
/// `engram_skills` is [`apply`]'s as well. A known listing whose digests
/// differ from the ones the receipt recorded runs a reconcile; an unknown one
/// never starts one on its own, and an apply that runs for another reason
/// keeps every skill engram copy as it is.
pub fn session_notices(
    global: &GlobalConfig,
    receipt_path: &Path,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
    engram_skills: &EngramSkills,
    env_domains: &HashSet<&str>,
) -> Vec<String> {
    session_notices_holding(
        global,
        receipt_path,
        harnesses,
        skills_over_mcp,
        engram_skills,
        env_domains,
        &HashSet::new(),
    )
}

/// [`session_notices`] that keeps what is installed for the `held` domains
/// as it is ([`apply_holding`]): a held domain's rows are neither drift nor
/// removed.
pub fn session_notices_holding(
    global: &GlobalConfig,
    receipt_path: &Path,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
    engram_skills: &EngramSkills,
    env_domains: &HashSet<&str>,
    held: &HashSet<String>,
) -> Vec<String> {
    // The pending block needs neither the receipt nor any hashing (read_dir
    // counts only), so it is built first and always appended last.
    let decisions = machine_decisions(global);
    let pending_lines = render_pending(&session_pending(global, &decisions, env_domains));

    // Opted-in file domains, in config order. A virtual domain ships no
    // folder artifacts, so it is never walked here; its skill engrams come
    // with `engram_skills`.
    let opted: Vec<(&String, &DomainEntry, &Provision)> = global
        .domains
        .iter()
        .filter(|(_, e)| !e.is_virtual())
        .filter_map(|(name, e)| {
            let decision = decisions.get(name)?.installing()?;
            Some((name, e, decision))
        })
        .collect();
    // Skill engrams can be copied with no file domain opted in (a virtual
    // domain's), and the last of them can leave the listing.
    let engrams_in_play = || match engram_skills {
        EngramSkills::Known(listing) if !listing.is_empty() => true,
        EngramSkills::Known(_) => load(receipt_path)
            .is_ok_and(|r| !r.engram_skills.is_empty() || !r.engram_copies.is_empty()),
        EngramSkills::Unknown => false,
    };
    // A domain whose MANIFEST stopped allowing can be the last one opted in:
    // what its default brought here still has to go.
    let default_withdrawn = || load(receipt_path).is_ok_and(|r| holds_told_defaults(&r));
    if opted.is_empty() && !engrams_in_play() && !default_withdrawn() {
        return pending_lines; // nothing opted in: only the pending block, if any
    }

    // A receipt that will not load is never regenerated from a hook - that is
    // an explicit apply's job. One advisory, then only the pending block.
    let mut receipt = match load(receipt_path) {
        Ok(receipt) => receipt,
        Err(_) => {
            let mut out = vec![corrupt_receipt_notice()];
            out.extend(pending_lines);
            return out;
        }
    };
    // A held domain's rows are out of the comparison: they stay as they are.
    let _ = take_held(&mut receipt, held);

    // Stat-only walk of each domain's file sources (no hashing) plus a light
    // scan of its MCP configs (few, small) for the drift check below.
    // The file walk is not filtered: `apply` stamps every scanned file, also
    // those the decision leaves out. The MCP scan is filtered by the same
    // decision `apply` uses, or a skipped server would read as drift on every
    // session.
    let mut walked: BTreeMap<String, BTreeMap<String, FileStat>> = BTreeMap::new();
    let mut fingerprints: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut mcp_artifacts: Vec<DomainArtifacts> = Vec::new();
    for (name, entry, decision) in &opted {
        let roots = resolve_source_roots(name, entry);
        let (mcp_roots, file_roots): (Vec<_>, Vec<_>) = roots
            .into_iter()
            .partition(|(kind, _)| *kind == ArtifactType::Mcps);
        walked.insert((*name).clone(), stat_file_sources(&file_roots));
        fingerprints.insert((*name).clone(), decision.fingerprint());
        let (arts, _scan_notices) = scan_domain(name, &mcp_roots);
        mcp_artifacts.push(filter_artifacts(&arts, decision));
    }

    let digests = match engram_skills {
        EngramSkills::Known(listing) => Some(engram_digests(listing)),
        EngramSkills::Unknown => None,
    };
    let work = matches!(
        prefilter(
            Some(&receipt),
            &walked,
            &fingerprints,
            harnesses,
            skills_over_mcp,
            digests.as_ref(),
        ),
        SessionWork::Work
    ) || skill_names_moved(global, &opted, &walked, engram_skills, &receipt)
        || mcp_drift(&mcp_artifacts, &receipt, harnesses);
    if !work {
        return pending_lines; // everything already current: skip apply entirely
    }

    // Something drifted: reconcile file artifacts now and defer MCP changes.
    let mut out = Vec::new();
    match apply_holding(
        global,
        receipt_path,
        harnesses,
        skills_over_mcp,
        engram_skills,
        &mut DeferringMcpRunner,
        env_domains,
        held,
    ) {
        Ok(report) => {
            let file_changes = report
                .harnesses
                .iter()
                .flat_map(|(_, actions)| actions)
                .filter(|a| is_file_change(a.status))
                .count();
            if file_changes > 0 {
                out.push(reconcile_summary_notice(file_changes));
            }
            out.extend(report.notices);
            let deferred = report
                .harnesses
                .iter()
                .flat_map(|(_, actions)| actions)
                .any(|a| a.status == ActionStatus::McpDeferred);
            if deferred {
                out.push(mcp_deferred_notice());
            }
        }
        Err(_) => out.push(save_failed_notice()),
    }
    out.extend(pending_lines);
    out
}

/// What [`take_held`] took out of a receipt, kept in memory: the held
/// domains' rows, put back before the receipt is saved.
#[derive(Debug, Default)]
struct HeldRows {
    sources: BTreeMap<String, DomainSources>,
    files: Vec<(String, String, InstalledFile)>,
    mcps: Vec<(String, String, InstalledMcp)>,
    skill_names: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

/// Take every row of the `held` domains out of `receipt`, in memory.
fn take_held(receipt: &mut ProvisionReceipt, held: &HashSet<String>) -> HeldRows {
    let mut rows = HeldRows::default();
    if held.is_empty() {
        return rows;
    }
    receipt.sources.retain(|domain, stamps| {
        if held.contains(domain) {
            rows.sources.insert(domain.clone(), stamps.clone());
            false
        } else {
            true
        }
    });
    receipt.skill_names.retain(|domain, names| {
        if held.contains(domain) {
            rows.skill_names.insert(domain.clone(), names.clone());
            false
        } else {
            true
        }
    });
    for (harness, state) in &mut receipt.harnesses {
        state.files.retain(|key, row| {
            if held.contains(&row.domain) {
                rows.files.push((harness.clone(), key.clone(), row.clone()));
                false
            } else {
                true
            }
        });
        state.mcps.retain(|name, row| {
            if held.contains(&row.domain) {
                rows.mcps.push((harness.clone(), name.clone(), row.clone()));
                false
            } else {
                true
            }
        });
    }
    rows
}

/// `desired` without what a held row of `harness` holds: its exact keys,
/// every skill folder and skill it holds (as [`without_kept_skills`] keeps a
/// skill engram copy), and its MCP servers by name.
fn without_held(desired: DesiredSet, held: &HeldRows, harness: &str) -> DesiredSet {
    let files: BTreeMap<String, InstalledFile> = held
        .files
        .iter()
        .filter(|(h, _, _)| h == harness)
        .map(|(_, key, row)| (key.clone(), row.clone()))
        .collect();
    let mcps: BTreeSet<&str> = held
        .mcps
        .iter()
        .filter(|(h, _, _)| h == harness)
        .map(|(_, name, _)| name.as_str())
        .collect();
    if files.is_empty() && mcps.is_empty() {
        return desired;
    }
    let mut desired = without_kept_skills(desired, &files);
    desired.files.retain(|key, _| !files.contains_key(key));
    desired.mcps.retain(|name, _| !mcps.contains(name.as_str()));
    desired
}

/// Put held file and MCP rows back into `receipt`. No desired set held
/// their keys ([`without_held`]), so each goes back where it was.
fn restore_held_rows(
    receipt: &mut ProvisionReceipt,
    files: Vec<(String, String, InstalledFile)>,
    mcps: Vec<(String, String, InstalledMcp)>,
) {
    for (harness, key, row) in files {
        receipt
            .harnesses
            .entry(harness)
            .or_default()
            .files
            .insert(key, row);
    }
    for (harness, name, row) in mcps {
        receipt
            .harnesses
            .entry(harness)
            .or_default()
            .mcps
            .insert(name, row);
    }
}

/// Whether the receipt still records a file or an MCP server from a domain
/// whose default once installed things here
/// ([`ProvisionReceipt::default_told`]).
fn holds_told_defaults(receipt: &ProvisionReceipt) -> bool {
    !receipt.default_told.is_empty() && !domains_held(receipt).is_disjoint(&receipt.default_told)
}

/// The domains the receipt records a file or an MCP server of, in any
/// harness.
fn domains_held(receipt: &ProvisionReceipt) -> BTreeSet<String> {
    receipt
        .harnesses
        .values()
        .flat_map(|state| {
            let files = state.files.values().map(|row| &row.domain);
            files.chain(state.mcps.values().map(|row| &row.domain))
        })
        .cloned()
        .collect()
}

/// The mtime (Unix seconds) and size of one source file, the stat-only
/// fingerprint the session prefilter compares against a receipt stamp without
/// ever hashing the file's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStat {
    /// Modification time, Unix seconds, truncated exactly like [`stamp_source`].
    mtime: i64,
    /// File size in bytes.
    size: u64,
}

/// Whether the session prefilter found anything worth reconciling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionWork {
    /// Every opted-in domain's file sources match the receipt, every requested
    /// harness is already recorded and the decision set is unchanged: skip apply.
    NoWork,
    /// Something drifted: run apply to reconcile it.
    Work,
    /// The receipt could not be read: surface one advisory, attempt nothing.
    Advisory,
}

/// Decide, without hashing a single file, whether the session needs to run
/// apply. Pure over its inputs so the whole decision table is unit-testable:
/// `receipt` is `None` for a receipt that would not load (giving
/// [`SessionWork::Advisory`]), `walked` maps each opted-in file domain to the
/// mtime-and-size stat of every source file, and `harnesses` is the set that
/// must each already be recorded.
///
/// [`SessionWork::Work`] on any of: a stamp whose mtime or size moved, a source
/// file added or removed, an opted-in domain the receipt never stamped (a fresh
/// opt-in), a stamped domain no longer opted in (a fresh opt-out) or a harness
/// with no receipt entry yet (freshly installed - stamps alone never prove a
/// harness current, the same reason `apply`'s doc comment gives) or skills
/// records that sit under the wrong row: a folder's records under a harness
/// that no longer owns it, or a departed harness's copies an installed one
/// still reads ([`StrandedSkills`], the cover of a read-covered harness left),
/// or a domain whose decision fingerprint in `fingerprints` differs from the
/// one stamped at the last apply (a hand-edited pick; a receipt without a
/// fingerprint matches plain `true`), or a harness whose recorded
/// [`HarnessState::skills_over_mcp`] differs from this session's
/// `skills_over_mcp` (its skill files must go or come back), or a skill
/// engram listing (`engram_digests`, `None` when no daemon answered) whose
/// digests differ from [`ProvisionReceipt::engram_skills`] or whose keys
/// differ from [`ProvisionReceipt::engram_copies`]. MCP drift is
/// judged separately by [`mcp_drift`], since MCP configs carry no source
/// stamp.
fn prefilter(
    receipt: Option<&ProvisionReceipt>,
    walked: &BTreeMap<String, BTreeMap<String, FileStat>>,
    fingerprints: &BTreeMap<String, Option<String>>,
    harnesses: &[HarnessKind],
    skills_over_mcp: &[HarnessKind],
    engram_digests: Option<&BTreeMap<String, BTreeMap<String, String>>>,
) -> SessionWork {
    let Some(receipt) = receipt else {
        return SessionWork::Advisory;
    };

    if let Some(digests) = engram_digests {
        // The digests against the settled record, the keys against the copy
        // marks: a skill that left the listing while it was unsettled is in
        // the marks alone, and its copies must retire.
        let keys_moved = digests.len() != receipt.engram_copies.len()
            || digests.iter().any(|(domain, files)| {
                receipt
                    .engram_copies
                    .get(domain)
                    .is_none_or(|keys| !files.keys().eq(keys.iter()))
            });
        if *digests != receipt.engram_skills || keys_moved {
            return SessionWork::Work;
        }
    }

    // The decision set (opted-in file domains = the keys of `walked`) must be
    // exactly the domains the receipt last stamped, both ways.
    if walked.len() != receipt.sources.len()
        || !walked.keys().all(|d| receipt.sources.contains_key(d))
    {
        return SessionWork::Work;
    }

    // Every stamped file must still be on disk at the same mtime and size, and
    // no new file may have appeared under a root.
    for (domain, files) in walked {
        let Some(stamped) = receipt.sources.get(domain) else {
            return SessionWork::Work; // unreachable: set equality checked above
        };
        let fingerprint = fingerprints.get(domain).cloned().flatten();
        if stamped.decision != fingerprint {
            return SessionWork::Work;
        }
        if files.len() != stamped.files.len() {
            return SessionWork::Work;
        }
        for (key, stat) in files {
            match stamped.files.get(key) {
                Some(stamp) if stamp.mtime == stat.mtime && stamp.size == stat.size => {}
                _ => return SessionWork::Work,
            }
        }
    }

    // A requested harness recorded nowhere yet (freshly installed) needs a
    // first pass even when every source file is untouched.
    if harnesses
        .iter()
        .any(|h| !receipt.harnesses.contains_key(h.id()))
    {
        return SessionWork::Work;
    }

    // A changed delivery, or a harness that reads skills over MCP and still
    // records skill files (a reconcile that failed, a hand-edited receipt).
    if harnesses.iter().any(|h| {
        let over_mcp = skills_over_mcp.contains(h);
        receipt
            .harnesses
            .get(h.id())
            .is_some_and(|st| st.skills_over_mcp != over_mcp || (over_mcp && holds_skills(st)))
    }) {
        return SessionWork::Work;
    }

    // Without a listing, an apply keeps every skill engram copy where it is
    // (`take_engram_rows`), so those rows are no misplacement it could
    // settle: judged without them, or a covered harness holding copies would
    // run an apply at every start until a daemon answers.
    let writers = skill_writers(harnesses, skills_over_mcp);
    let misplaced = if engram_digests.is_none() {
        let mut without_kept = receipt.clone();
        take_engram_rows(&mut without_kept, skills_over_mcp);
        skills_records_misplaced(&without_kept, harnesses, &writers)
    } else {
        skills_records_misplaced(receipt, harnesses, &writers)
    };
    if misplaced {
        return SessionWork::Work;
    }

    SessionWork::NoWork
}

/// Whether the skills would be copied under other names than the receipt
/// recorded ([`ProvisionReceipt::skill_names`]). No source file has to move
/// for that: a MANIFEST's `domain_name` changed, or the last apply was one of
/// 0.38.1 or older, which mixed two skills of one name in one folder. Works
/// on what the session start has already: the walked names, the decisions and
/// the optional marks of the last apply, which hold since a changed
/// `SKILL.md` is work for the prefilter anyway.
fn skill_names_moved(
    global: &GlobalConfig,
    opted: &[(&String, &DomainEntry, &Provision)],
    walked: &BTreeMap<String, BTreeMap<String, FileStat>>,
    engram_skills: &EngramSkills,
    receipt: &ProvisionReceipt,
) -> bool {
    let mut folders = clash::NamesByDomain::new();
    for (domain, _, decision) in opted {
        let optional = receipt.sources.get(*domain).map(|s| &s.optional);
        let names: BTreeSet<String> = walked
            .get(*domain)
            .into_iter()
            .flat_map(|files| files.keys())
            .filter_map(|key| clash::split_skill_key(key))
            .map(|(name, _)| name.to_string())
            .collect();
        let selected = names
            .into_iter()
            .filter(|name| {
                let key = skill_key(name);
                let marked = optional.is_some_and(|keys| keys.contains(&key));
                decision.selects(&key, marked)
            })
            .collect();
        folders.insert((*domain).clone(), selected);
    }
    let engrams = engram_names(engram_skills, receipt);
    SkillNames::resolve(global, &folders, &engrams).copies != receipt.skill_names
}

/// Whether any requested harness's recorded MCP servers differ from what the
/// opted-in domains would provision right now. MCP configs carry no source
/// stamp - the receipt's `sources` tracks file artifacts only - so this is the
/// one place the session path rescans, which stays cheap because MCP configs
/// are always few and small. `mcp_artifacts` holds each opted-in domain's
/// freshly scanned MCP set (its files left empty), already passed through
/// [`filter_artifacts`] with the domain's decision; the comparison mirrors what
/// `apply` would act on for each harness, so a match here means apply would
/// raise no MCP action at all.
fn mcp_drift(
    mcp_artifacts: &[DomainArtifacts],
    receipt: &ProvisionReceipt,
    harnesses: &[HarnessKind],
) -> bool {
    for &harness in harnesses {
        let (desired, _notices) = desired_set(harness, mcp_artifacts);
        let desired_shas: BTreeMap<&str, &str> = desired
            .mcps
            .iter()
            .map(|(name, mcp)| (name.as_str(), mcp.sha256.as_str()))
            .collect();
        let recorded_shas: BTreeMap<&str, &str> = receipt
            .harnesses
            .get(harness.id())
            .map(|state| {
                state
                    .mcps
                    .iter()
                    .map(|(name, mcp)| (name.as_str(), mcp.sha256.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        if desired_shas != recorded_shas {
            return true;
        }
    }
    false
}

// --- session-start stat walk (no hashing) -----------------------------------

/// Stat-only walk of a domain's file source roots (skills, commands, agents;
/// never MCP configs, which carry no stamp). Mirrors `model`'s scan selection
/// exactly - a skill dir needs its `SKILL.md`, commands are `*.md` at any
/// depth, agents are top-level `*.md` - so the keys line up with the stamps
/// `apply` wrote, while reading only metadata, never a file's bytes. A hostile
/// path component is skipped the same way the scan skips it, so a walked key
/// can never diverge from a stamped one over an unsafe name.
fn stat_file_sources(roots: &[(ArtifactType, PathBuf)]) -> BTreeMap<String, FileStat> {
    let mut out = BTreeMap::new();
    for (kind, root) in roots {
        match kind {
            ArtifactType::Skills => stat_skills(root, &mut out),
            ArtifactType::Commands => stat_commands(root, &mut out),
            ArtifactType::Agents => stat_agents(root, &mut out),
            ArtifactType::Mcps => {} // never stamped: judged by mcp_drift instead
        }
    }
    out
}

/// The mtime (Unix seconds) and size of `path`, or `None` when its metadata
/// cannot be read - computed exactly like the stamp [`stamp_source`] writes, so
/// the two are directly comparable.
fn file_stat(path: &Path) -> Option<FileStat> {
    // Metadata-readable is a looser bar than `hash_file`'s content read in
    // `scan_domain`, and that asymmetry is intentional and safe: a file whose
    // metadata reads here but whose bytes later fail to read only makes the
    // stat walk over-report a key relative to a real scan, which triggers a
    // harmless idempotent apply, never a missed change.
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(FileStat {
        mtime: mtime as i64,
        size: meta.len(),
    })
}

/// Recursively collect every visible file under `dir` as `(rel, FileStat)`
/// pairs, `rel` joined with `/` from the walk root - the stat-only twin of
/// `model`'s `walk_visible`. Hidden entries and symlinks are skipped the same
/// way, so this walk sees exactly the files the scan would.
fn walk_visible_stat(dir: &Path, rel: &mut Vec<String>, out: &mut Vec<(String, FileStat)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            rel.push(name);
            walk_visible_stat(&path, rel, out);
            rel.pop();
        } else if file_type.is_file()
            && let Some(stat) = file_stat(&path)
        {
            rel.push(name);
            out.push((rel.join("/"), stat));
            rel.pop();
        }
    }
}

/// Stat every file of each `SKILL.md`-bearing skill directory under `root`,
/// keyed `skills/<skill-dir>/<path-within-skill>` - the stat-only mirror of
/// `model`'s `scan_skills`.
fn stat_skills(root: &Path, out: &mut BTreeMap<String, FileStat>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !is_plain_component(&name) {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let skill_dir = entry.path();
        if !skill_dir.join("SKILL.md").is_file() {
            continue;
        }
        let mut visible = Vec::new();
        walk_visible_stat(&skill_dir, &mut Vec::new(), &mut visible);
        for (rel_in_skill, stat) in visible {
            if rel_in_skill.split('/').all(is_plain_component) {
                out.insert(format!("skills/{name}/{rel_in_skill}"), stat);
            }
        }
    }
}

/// Stat every `*.md` file under `root` at any depth, keyed `commands/<rel>` -
/// the stat-only mirror of `model`'s `scan_commands`.
fn stat_commands(root: &Path, out: &mut BTreeMap<String, FileStat>) {
    let mut visible = Vec::new();
    walk_visible_stat(root, &mut Vec::new(), &mut visible);
    for (rel, stat) in visible {
        if Path::new(&rel).extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        if rel.split('/').all(is_plain_component) {
            out.insert(format!("commands/{rel}"), stat);
        }
    }
}

/// Stat every top-level `*.md` or `*.toml` file directly inside `root` (no
/// recursion), keyed `agents/<file>` - the stat-only mirror of `model`'s
/// `scan_agents`, matching its `.md`-or-`.toml` selection so a walked key never
/// diverges from a stamped one over a Codex-dialect agent.
fn stat_agents(root: &Path, out: &mut BTreeMap<String, FileStat>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !is_plain_component(&name) {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        if !file_type.is_file() || !matches!(ext, Some("md") | Some("toml")) {
            continue;
        }
        if let Some(stat) = file_stat(&path) {
            out.insert(format!("agents/{name}"), stat);
        }
    }
}

// --- session-start pending block (read_dir counts, no hashing) --------------

/// Undecided declaring domains that ship at least one artifact, with per-type
/// counts taken at read_dir level - never hashing, unlike [`collect_pending`]
/// which the (non hook) apply and status paths can afford. This is what the
/// session pending block names for the agent to raise with the user.
/// `env_domains` is the same exclusion `collect_pending` documents: an
/// env-defined domain is never included, since its `provision` decision can
/// never be recorded. Nor is a domain whose MANIFEST sets the default.
fn session_pending(
    global: &GlobalConfig,
    decisions: &HashMap<String, EffectiveDecision>,
    env_domains: &HashSet<&str>,
) -> Vec<PendingDomain> {
    let mut pending = Vec::new();
    for (name, entry) in &global.domains {
        if decisions.get(name).is_some_and(|d| d.decision().is_some())
            || env_domains.contains(name.as_str())
        {
            continue;
        }
        let Some(manifest) = read_manifest(entry) else {
            continue;
        };
        if manifest.provisioning().is_none() {
            continue;
        }
        let roots = resolve_source_roots(name, entry);
        let counts = count_source_roots(&roots);
        if counts.values().copied().sum::<usize>() == 0 {
            continue; // declares a section but ships nothing
        }
        pending.push(PendingDomain {
            domain: name.clone(),
            counts,
        });
    }
    pending
}

/// Per-[`ArtifactType`] artifact counts for a domain's resolved source roots,
/// at read_dir level and never hashing. File kinds reuse the scan-mirroring
/// stat walk; a skill is counted once per skill directory (mirroring
/// [`count_artifacts`]'s skill-granularity contract), never once per file
/// underneath it. MCP configs are counted as the `*.json` files their root
/// holds, without parsing them, keeping the pending block's "count, do not
/// hash" contract.
fn count_source_roots(roots: &[(ArtifactType, PathBuf)]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for (kind, root) in roots {
        let n = match kind {
            ArtifactType::Skills => {
                let mut m = BTreeMap::new();
                stat_skills(root, &mut m);
                m.keys()
                    .filter_map(|key| key.strip_prefix("skills/"))
                    .filter_map(|rel| rel.split('/').next())
                    .collect::<HashSet<_>>()
                    .len()
            }
            ArtifactType::Commands => {
                let mut m = BTreeMap::new();
                stat_commands(root, &mut m);
                m.len()
            }
            ArtifactType::Agents => {
                let mut m = BTreeMap::new();
                stat_agents(root, &mut m);
                m.len()
            }
            ArtifactType::Mcps => count_json_files(root),
        };
        if n > 0 {
            *counts.entry(kind.id().to_string()).or_insert(0) += n;
        }
    }
    counts
}

/// The number of visible top-level `*.json` files in `root`, the read_dir-level
/// count of MCP configs a domain ships.
fn count_json_files(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            !name.starts_with('.')
                && e.file_type().map(|t| t.is_file()).unwrap_or(false)
                && Path::new(&name).extension().and_then(|x| x.to_str()) == Some("json")
        })
        .count()
}

// --- session-start notice text ----------------------------------------------

/// Whether an [`ActionStatus`] is a file artifact that was actually written or
/// removed, so the session summary counts only real file changes and skips the
/// receipt-only adoption, the left-in-place foreign file and every MCP row.
fn is_file_change(status: ActionStatus) -> bool {
    matches!(
        status,
        ActionStatus::Installed
            | ActionStatus::Updated
            | ActionStatus::UpdatedBackup
            | ActionStatus::Removed
            | ActionStatus::RetiredBackup
    )
}

/// One line per undecided domain that ships artifacts, naming its per-type
/// counts and how to decide - ask the user for all, none or a pick, then apply
/// it with the `provision` tool or the CLI. Counts only: no frontmatter is
/// read here, so the hook keeps its latency budget; `provision status` lists
/// each artifact and its optional mark. Empty when nothing is pending.
fn render_pending(pending: &[PendingDomain]) -> Vec<String> {
    pending
        .iter()
        .map(|p| pending_line(&p.domain, &p.counts))
        .collect()
}

/// The session-start line for one undecided domain that ships artifacts,
/// with its per-type counts when `counts` holds any: the same words for a
/// local domain and for a domain from a connected server, whose counts this
/// machine does not know.
pub fn pending_line(domain: &str, counts: &BTreeMap<String, usize>) -> String {
    let counted = if counts.is_empty() {
        String::new()
    } else {
        format!(" ({})", render_counts(counts))
    };
    format!(
        "[crystalline] The `{domain}` domain ships artifacts to provision{counted} but has no decision yet - ask the user whether to install all, none or only some of them, then apply the answer with the `provision` tool (allow, deny, take or skip) or `crystalline provision allow {domain}`."
    )
}

/// A domain's artifact counts as `kind: n` pairs in [`ArtifactType`]
/// declaration order, for a pending line - for example
/// `skills: 2, commands: 1`. An id that names no kind goes last.
fn render_counts(counts: &BTreeMap<String, usize>) -> String {
    const ORDER: [ArtifactType; 4] = [
        ArtifactType::Skills,
        ArtifactType::Commands,
        ArtifactType::Agents,
        ArtifactType::Mcps,
    ];
    let mut pairs: Vec<(&String, &usize)> = counts.iter().collect();
    pairs.sort_by_key(|(kind, _)| {
        ORDER
            .iter()
            .position(|k| k.id() == kind.as_str())
            .unwrap_or(ORDER.len())
    });
    pairs
        .into_iter()
        .map(|(kind, n)| format!("{kind}: {n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The most names of one kind [`default_notice`] lists; the rest is counted.
/// MCP servers are always listed in full.
const DEFAULT_NOTICE_NAMES: usize = 8;

/// The notice for a domain whose MANIFEST allows what it ships, the first
/// time that installs something here: every kind with its names, the MCP
/// servers apart since a session start never registers one, and how to opt
/// out. `None` when nothing arrives. `by_env` is whether an environment
/// variable defines the domain, where this machine can keep no decision.
///
/// The names come from a domain's files, which a teammate may have pushed,
/// and the line is printed to a terminal, so each goes through
/// [`printable_line`](seen_skills::printable_line).
fn default_notice(artifacts: &DomainArtifacts, by_env: bool) -> Option<String> {
    // Kinds in listing order, each with its keys.
    let mut brought: BTreeMap<u8, (ArtifactType, BTreeSet<String>)> = BTreeMap::new();
    for file in &artifacts.files {
        brought
            .entry(model::kind_order(file.kind))
            .or_insert_with(|| (file.kind, BTreeSet::new()))
            .1
            .insert(artifact_key(file));
    }
    let mcps: BTreeSet<String> = artifacts.mcps.iter().map(mcp_key).collect();
    if brought.is_empty() && mcps.is_empty() {
        return None;
    }
    let shown = |key: &String| format!("`{}`", seen_skills::printable_line(key));
    let domain = &artifacts.domain;
    let mut out = format!(
        "The `{domain}` domain allows what it ships for everybody who made no decision (`provisioning: allow` in its MANIFEST)."
    );
    if !brought.is_empty() {
        let mut parts: Vec<String> = Vec::new();
        for (kind, keys) in brought.values() {
            parts.extend(keys.iter().take(DEFAULT_NOTICE_NAMES).map(shown));
            let more = keys.len().saturating_sub(DEFAULT_NOTICE_NAMES);
            if more > 0 {
                parts.push(format!("{more} more {}", kind.id()));
            }
        }
        out.push_str(&format!(" It brings {}.", parts.join(", ")));
    }
    if !mcps.is_empty() {
        out.push_str(&format!(
            " It also ships MCP servers, which `crystalline provision` registers in your harnesses: {}.",
            mcps.iter().map(shown).collect::<Vec<_>>().join(", ")
        ));
    }
    if by_env {
        out.push_str(
            " An environment variable defines this domain, so this machine cannot keep a decision of its own about it.",
        );
    } else {
        out.push_str(&format!(
            " To leave one out, run `crystalline provision skip {} <kind>/<name>`. To take none, run `crystalline provision deny {}`.",
            artifacts.domain, artifacts.domain
        ));
    }
    Some(out)
}

/// The summary line for a session that reconciled `changes` file artifacts.
fn reconcile_summary_notice(changes: usize) -> String {
    format!(
        "[crystalline] Refreshed {} from your opted-in domains for this session.",
        crate::text::plural(changes, "provisioned artifact", "provisioned artifacts")
    )
}

/// The single line raised when the session deferred one or more MCP changes.
fn mcp_deferred_notice() -> String {
    "[crystalline] MCP server changes are waiting - apply them with the `provision` tool or `crystalline provision`.".to_string()
}

/// The advisory for a receipt that would not load: a hook never rebuilds it, so
/// this points at the explicit run that will.
fn corrupt_receipt_notice() -> String {
    "[crystalline] Your provisioning memory could not be read - run `crystalline provision` to rebuild it and reconcile your domains.".to_string()
}

/// The advisory for an apply that reconciled but could not save its receipt.
fn save_failed_notice() -> String {
    "[crystalline] Could not save your provisioning memory this session - run `crystalline provision` to reconcile your domains.".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- installed_harnesses --------------------------------------------------

    #[test]
    fn a_missing_install_receipt_is_no_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        assert!(installed_harnesses(&dir.path().join("missing.json")).is_empty());
    }

    #[test]
    fn a_corrupt_install_receipt_is_no_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        std::fs::write(&path, "{ nope").unwrap();
        assert!(installed_harnesses(&path).is_empty());
    }

    #[test]
    fn cli_shaped_receipt_dedupes_scopes_skips_unknown_ids_and_orders_by_declaration() {
        // The exact shape `crates/cli/src/receipt.rs` writes, spelled out here
        // rather than imported: core must never depend on the cli crate. A
        // user-scope and a project-scope claude-code install collapse to one
        // entry; an unknown harness id is skipped; codex (declared after
        // claude-code but written first in the file) still comes out after it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        std::fs::write(
            &path,
            r#"{
                "format": 1,
                "installs": [
                    {
                        "harness": "codex",
                        "scope": "user",
                        "version": "0.7.3",
                        "parts": {"mcp": false, "hooks": true, "skills": true},
                        "skills": []
                    },
                    {
                        "harness": "claude-code",
                        "scope": "user",
                        "version": "0.7.3",
                        "parts": {"mcp": true, "hooks": true, "skills": true},
                        "skills": [{"name": "crystalline-routing", "sha256": "abc"}]
                    },
                    {
                        "harness": "claude-code",
                        "scope": "project",
                        "project_path": "/repo",
                        "version": "0.7.3",
                        "parts": {"mcp": true, "hooks": true, "skills": true},
                        "skills": []
                    },
                    {
                        "harness": "some-future-harness",
                        "scope": "user",
                        "version": "0.9.0",
                        "parts": {"mcp": true, "hooks": true, "skills": true},
                        "skills": []
                    }
                ]
            }"#,
        )
        .unwrap();

        let harnesses = installed_harnesses(&path);
        assert_eq!(harnesses, vec![HarnessKind::ClaudeCode, HarnessKind::Codex]);
    }

    // --- harnesses_with_hooks -------------------------------------------------

    #[test]
    fn a_missing_or_corrupt_receipt_is_no_hooked_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        assert!(harnesses_with_hooks(&dir.path().join("missing.json")).is_empty());
        let path = dir.path().join("installs.json");
        std::fs::write(&path, "{ nope").unwrap();
        assert!(harnesses_with_hooks(&path).is_empty());
    }

    #[test]
    fn only_records_that_actually_wired_hooks_count_as_hooked() {
        // codex was installed with --skip-hooks and copilot's record carries no
        // parts block at all, so neither onboards itself at session start;
        // claude-code did wire hooks, at project scope only, and counts.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        std::fs::write(
            &path,
            r#"{
                "format": 1,
                "installs": [
                    {
                        "harness": "codex",
                        "scope": "user",
                        "version": "0.11.0",
                        "parts": {"mcp": true, "hooks": false, "skills": true},
                        "skills": []
                    },
                    {
                        "harness": "copilot",
                        "scope": "user",
                        "version": "0.11.0",
                        "skills": []
                    },
                    {
                        "harness": "claude-code",
                        "scope": "project",
                        "project_path": "/repo",
                        "version": "0.11.0",
                        "parts": {"mcp": true, "hooks": true, "skills": true},
                        "skills": []
                    }
                ]
            }"#,
        )
        .unwrap();

        assert_eq!(
            installed_harnesses(&path),
            vec![
                HarnessKind::ClaudeCode,
                HarnessKind::Codex,
                HarnessKind::Copilot
            ],
            "all three are installed"
        );
        assert_eq!(
            harnesses_with_hooks(&path),
            vec![HarnessKind::ClaudeCode],
            "only the one whose install wired hooks"
        );
    }

    #[test]
    fn an_uninstalled_harness_leaves_no_hooked_record() {
        // `uninstall` removes the row outright, so the receipt that remains
        // simply does not mention the harness.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        std::fs::write(&path, r#"{ "format": 1, "installs": [] }"#).unwrap();
        assert!(harnesses_with_hooks(&path).is_empty());
    }

    /// Both lists follow `HarnessKind::ALL`, so the new harnesses are read
    /// from the receipt and come out in declaration order, whatever row
    /// order install left behind.
    #[test]
    fn the_new_harnesses_are_listed_in_declaration_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        std::fs::write(
            &path,
            r#"{
                "format": 1,
                "installs": [
                    {
                        "harness": "qwen",
                        "scope": "user",
                        "version": "0.22.1",
                        "parts": {"mcp": true, "hooks": true, "skills": true},
                        "skills": []
                    },
                    {
                        "harness": "claude-code",
                        "scope": "user",
                        "version": "0.22.1",
                        "parts": {"mcp": true, "hooks": false, "skills": true},
                        "skills": []
                    },
                    {
                        "harness": "cursor",
                        "scope": "user",
                        "version": "0.22.1",
                        "parts": {"mcp": true, "hooks": true, "skills": true},
                        "skills": []
                    }
                ]
            }"#,
        )
        .unwrap();

        assert_eq!(
            installed_harnesses(&path),
            vec![
                HarnessKind::ClaudeCode,
                HarnessKind::Cursor,
                HarnessKind::Qwen
            ]
        );
        assert_eq!(
            harnesses_with_hooks(&path),
            vec![HarnessKind::Cursor, HarnessKind::Qwen],
            "the same order, only the rows that wired hooks"
        );
    }

    // --- skill delivery in the install receipt --------------------------------

    /// One receipt row in the shape the cli writes, with extra fields spliced
    /// in as raw JSON (`""` for none).
    fn delivery_row_json(harness: &str, scope: &str, extra: &str) -> String {
        let project = if scope == "project" {
            r#""project_path": "/repo","#
        } else {
            ""
        };
        let extra = if extra.is_empty() {
            String::new()
        } else {
            format!(",{extra}")
        };
        format!(
            r#"{{"harness": "{harness}", "scope": "{scope}", {project} "version": "0.38.0", "parts": {{"mcp": true, "hooks": true, "skills": true}}, "skills": []{extra}}}"#
        )
    }

    fn write_receipt(path: &Path, rows: &[String], top_extra: &str) {
        std::fs::write(
            path,
            format!(
                r#"{{"format": 1, {top_extra} "installs": [{}]}}"#,
                rows.join(",")
            ),
        )
        .unwrap();
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn the_delivery_reads_the_user_row_and_absent_means_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(
            &path,
            &[
                delivery_row_json("claude-code", "project", r#""skills_delivery": "files""#),
                delivery_row_json("claude-code", "user", r#""skills_delivery": "mcp""#),
                delivery_row_json("codex", "user", ""),
            ],
            "",
        );
        assert_eq!(
            skill_delivery(&path, HarnessKind::ClaudeCode),
            Some(SkillDelivery::Mcp),
            "the user row decides, not the project row before it"
        );
        assert_eq!(
            skill_delivery(&path, HarnessKind::Codex),
            Some(SkillDelivery::Files),
            "a user row without the field reads files"
        );
        assert_eq!(skill_delivery(&path, HarnessKind::Cursor), None, "no row");

        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, "{ nope").unwrap();
        assert_eq!(skill_delivery(&corrupt, HarnessKind::ClaudeCode), None);
        assert_eq!(
            skill_delivery(&dir.path().join("missing.json"), HarnessKind::ClaudeCode),
            None
        );
    }

    #[test]
    fn the_delivery_row_carries_the_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(
            &path,
            &[
                delivery_row_json(
                    "claude-code",
                    "user",
                    r#""skills_delivery": "mcp", "skills_list_seen_at": "2026-12-01T10:00:00Z", "sessions_since_seen": 3, "last_session_start": "2026-12-02T08:00:00Z""#,
                ),
                delivery_row_json("codex", "user", ""),
            ],
            "",
        );
        let row = delivery_row(&path, HarnessKind::ClaudeCode).unwrap();
        assert_eq!(row.delivery, Some(SkillDelivery::Mcp));
        assert!(row.mcp_part);
        assert_eq!(
            row.evidence,
            DeliveryEvidence {
                skills_list_seen_at: Some(Stamp::from_ymd_hms(2026, 12, 1, 10, 0, 0).unwrap()),
                sessions_since_seen: 3,
                last_session_start: Some(Stamp::from_ymd_hms(2026, 12, 2, 8, 0, 0).unwrap()),
                anthropic_base_url_set: false,
            }
        );
        assert_eq!(
            delivery_row(&path, HarnessKind::Codex),
            Some(DeliveryRow {
                delivery: None,
                evidence: DeliveryEvidence::default(),
                mcp_part: true,
            }),
            "a row without the fields has no delivery and no evidence"
        );
        let no_part = dir.path().join("no-part.json");
        write_receipt(
            &no_part,
            &[r#"{"harness": "codex", "scope": "user", "version": "0.38.0", "parts": {"hooks": true}, "skills": []}"#.to_string()],
            "",
        );
        assert!(
            !delivery_row(&no_part, HarnessKind::Codex).unwrap().mcp_part,
            "a row without parts.mcp has no MCP part"
        );
        assert_eq!(delivery_row(&path, HarnessKind::Cursor), None);
    }

    #[test]
    fn the_list_record_touches_one_field_of_one_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(
            &path,
            &[
                delivery_row_json("claude-code", "user", r#""skills_delivery": "files""#),
                delivery_row_json("claude-code", "project", ""),
            ],
            r#""a_future_key": {"kept": true},"#,
        );
        let before = read_json(&path);
        let t = Stamp::from_ymd_hms(2026, 12, 9, 12, 0, 0).unwrap();

        assert!(record_skills_list_seen(&path, HarnessKind::ClaudeCode, t).unwrap());
        let mut expected = before.clone();
        expected["installs"][0]["skills_list_seen_at"] =
            serde_json::Value::String("2026-12-09T12:00:00Z".to_string());
        assert_eq!(read_json(&path), expected, "only one field of one row");
        assert_eq!(read_json(&path)["a_future_key"]["kept"], true);
        assert_eq!(read_json(&path)["installs"][1], before["installs"][1]);

        let soon = t + crate::time::seconds(30);
        assert!(
            !record_skills_list_seen(&path, HarnessKind::ClaudeCode, soon).unwrap(),
            "a value under 60 s old is kept"
        );
        assert_eq!(read_json(&path), expected);

        let later = t + crate::time::seconds(61);
        assert!(record_skills_list_seen(&path, HarnessKind::ClaudeCode, later).unwrap());
        assert_eq!(
            read_json(&path)["installs"][0]["skills_list_seen_at"],
            "2026-12-09T12:01:01Z"
        );
    }

    #[test]
    fn the_list_record_skips_what_it_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let t = Stamp::from_ymd_hms(2026, 12, 9, 12, 0, 0).unwrap();

        let missing = dir.path().join("missing.json");
        assert!(!record_skills_list_seen(&missing, HarnessKind::ClaudeCode, t).unwrap());
        assert!(!missing.exists(), "no receipt is made up");

        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, "{ nope").unwrap();
        assert!(!record_skills_list_seen(&corrupt, HarnessKind::ClaudeCode, t).unwrap());
        assert_eq!(std::fs::read_to_string(&corrupt).unwrap(), "{ nope");

        let future = dir.path().join("future.json");
        let text = format!(
            r#"{{"format": 2, "installs": [{}]}}"#,
            delivery_row_json("claude-code", "user", "")
        );
        std::fs::write(&future, &text).unwrap();
        assert!(!record_skills_list_seen(&future, HarnessKind::ClaudeCode, t).unwrap());
        assert_eq!(std::fs::read_to_string(&future).unwrap(), text);

        let project_only = dir.path().join("project.json");
        write_receipt(
            &project_only,
            &[delivery_row_json("claude-code", "project", "")],
            "",
        );
        let text = std::fs::read_to_string(&project_only).unwrap();
        assert!(
            !record_skills_list_seen(&project_only, HarnessKind::ClaudeCode, t).unwrap(),
            "a project row is never a delivery row"
        );
        assert_eq!(std::fs::read_to_string(&project_only).unwrap(), text);
    }

    #[test]
    fn a_list_time_far_in_the_future_is_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        let t = Stamp::from_ymd_hms(2026, 12, 9, 12, 0, 0).unwrap();

        // An hour ahead is small skew: the throttle keeps it.
        write_receipt(
            &path,
            &[delivery_row_json(
                "claude-code",
                "user",
                r#""skills_list_seen_at": "2026-12-09T13:00:00Z""#,
            )],
            "",
        );
        assert!(!record_skills_list_seen(&path, HarnessKind::ClaudeCode, t).unwrap());
        assert_eq!(
            read_json(&path)["installs"][0]["skills_list_seen_at"],
            "2026-12-09T13:00:00Z"
        );

        // Two days ahead is a skewed clock: the record heals it.
        write_receipt(
            &path,
            &[delivery_row_json(
                "claude-code",
                "user",
                r#""skills_list_seen_at": "2026-12-11T12:00:00Z""#,
            )],
            "",
        );
        assert!(record_skills_list_seen(&path, HarnessKind::ClaudeCode, t).unwrap());
        assert_eq!(
            read_json(&path)["installs"][0]["skills_list_seen_at"],
            "2026-12-09T12:00:00Z"
        );
    }

    #[test]
    fn a_busy_lock_skips_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(&path, &[delivery_row_json("claude-code", "user", "")], "");
        let text = std::fs::read_to_string(&path).unwrap();
        let held = lock_install_receipt(&path, std::time::Duration::ZERO)
            .unwrap()
            .expect("the lock is free");
        let started = std::time::Instant::now();
        let t = Stamp::from_ymd_hms(2026, 12, 9, 12, 0, 0).unwrap();
        assert!(!record_skills_list_seen(&path, HarnessKind::ClaudeCode, t).unwrap());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(
            lock_install_receipt(&path, std::time::Duration::from_millis(20))
                .unwrap()
                .is_none(),
            "a second handle waits and gives up"
        );
        drop(held);
        assert!(
            lock_install_receipt(&path, std::time::Duration::ZERO)
                .unwrap()
                .is_some(),
            "dropping the file frees the lock"
        );
        assert!(dir.path().join("installs.json.lock").exists());
    }

    #[test]
    fn mcp_skills_lists_user_rows_on_mcp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(
            &path,
            &[
                delivery_row_json("codex", "user", r#""skills_delivery": "mcp""#),
                delivery_row_json("claude-code", "user", r#""skills_delivery": "mcp""#),
                delivery_row_json("cursor", "user", r#""skills_delivery": "files""#),
                delivery_row_json("gemini", "user", ""),
            ],
            "",
        );
        assert_eq!(
            harnesses_with_mcp_skills(&path),
            vec![HarnessKind::ClaudeCode, HarnessKind::Codex],
            "in declaration order"
        );

        let project = dir.path().join("project.json");
        write_receipt(
            &project,
            &[delivery_row_json(
                "claude-code",
                "project",
                r#""skills_delivery": "mcp""#,
            )],
            "",
        );
        assert!(
            harnesses_with_mcp_skills(&project).is_empty(),
            "a project row alone never moves to mcp"
        );
        assert!(harnesses_with_mcp_skills(&dir.path().join("missing.json")).is_empty());
    }

    #[test]
    fn an_unknown_delivery_in_the_row_reads_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("installs.json");
        write_receipt(
            &path,
            &[
                delivery_row_json(
                    "claude-code",
                    "user",
                    r#""skills_delivery": "carrier-pigeon""#,
                ),
                delivery_row_json("codex", "user", r#""skills_delivery": null"#),
            ],
            "",
        );
        let delivery = delivery_row(&path, HarnessKind::ClaudeCode)
            .unwrap()
            .delivery;
        assert_eq!(
            delivery,
            Some(SkillDelivery::Files),
            "an unknown value reads files, as skill_delivery reads it"
        );
        assert_eq!(
            skill_delivery(&path, HarnessKind::ClaudeCode),
            Some(SkillDelivery::Files)
        );
        let delivery = delivery_row(&path, HarnessKind::Codex).unwrap().delivery;
        assert_eq!(delivery, None, "null is no stored value");
    }

    #[test]
    fn a_fenced_receipt_takes_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("installs.json");
        let fence = crate::config::WriteFence::new(
            "inside an app package",
            vec![dir.path().to_path_buf()],
            Vec::new(),
        );
        let err = lock_install_receipt_in(&path, std::time::Duration::ZERO, Some(&fence))
            .expect_err("the fence refuses the lock file");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(
            !dir.path().join("state").exists(),
            "neither the folder nor the lock file is made"
        );
    }

    // --- any_domain_declares ---------------------------------------------------

    fn write_manifest(dir: &Path, bullets: &str) {
        let source = format!(
            "---\ntype: manifest\ntitle: harbor\npermalink: manifest\n---\n\n\
             # harbor\n\n\
             ## Scope\n\n- Coastal navigation knowledge\n\n\
             ## When to Use\n\n- When docking\n\n{bullets}"
        );
        std::fs::write(dir.join("MANIFEST.md"), source).unwrap();
    }

    #[test]
    fn any_domain_declares_true_when_a_file_domain_has_a_provisioning_section() {
        let dir = tempfile::tempdir().unwrap();
        write_manifest(dir.path(), "## Provisioning\n\n- skills: skills\n");
        let mut global = GlobalConfig::default();
        global
            .domains
            .insert("harbor".to_string(), DomainEntry::file(dir.path()));
        assert!(any_domain_declares(&global));
    }

    #[test]
    fn any_domain_declares_false_without_a_section_missing_manifest_or_virtual() {
        let no_section = tempfile::tempdir().unwrap();
        write_manifest(no_section.path(), "");
        let missing_manifest = tempfile::tempdir().unwrap();

        let mut global = GlobalConfig::default();
        global.domains.insert(
            "no-section".to_string(),
            DomainEntry::file(no_section.path()),
        );
        global.domains.insert(
            "no-manifest".to_string(),
            DomainEntry::file(missing_manifest.path()),
        );
        global
            .domains
            .insert("notes".to_string(), DomainEntry::virtual_domain());

        assert!(!any_domain_declares(&global));
    }

    // --- session prefilter ----------------------------------------------------

    fn stamp(mtime: i64, size: u64) -> SourceStamp {
        SourceStamp {
            mtime,
            size,
            sha256: String::new(),
        }
    }

    /// A receipt with one file domain `harbor` (two stamped files) provisioned
    /// into claude-code - the steady state each trigger below perturbs.
    fn steady_receipt() -> ProvisionReceipt {
        let mut receipt = ProvisionReceipt::default();
        receipt.sources.insert(
            "harbor".to_string(),
            DomainSources {
                files: BTreeMap::from([
                    ("skills/tide-tables/SKILL.md".to_string(), stamp(100, 10)),
                    ("agents/quartermaster.md".to_string(), stamp(200, 20)),
                ]),
                ..DomainSources::default()
            },
        );
        receipt
            .harnesses
            .insert("claude-code".to_string(), HarnessState::default());
        receipt
    }

    /// The config's fingerprints when every walked domain says plain `true`:
    /// no entry reads as `None`, the fingerprint of plain `true`.
    fn no_picks() -> BTreeMap<String, Option<String>> {
        BTreeMap::new()
    }

    #[test]
    fn prefilter_work_when_the_decision_fingerprint_changed() {
        let skip = Provision::All {
            except: vec!["skills/tide-tables".to_string()],
            also: Vec::new(),
        };
        let picks = BTreeMap::from([("harbor".to_string(), skip.fingerprint())]);
        assert_eq!(
            prefilter(
                Some(&steady_receipt()),
                &steady_walk(),
                &picks,
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::Work,
            "a hand-edited pick differs from the stamped plain true"
        );

        let mut receipt = steady_receipt();
        receipt.sources.get_mut("harbor").unwrap().decision = skip.fingerprint();
        assert_eq!(
            prefilter(
                Some(&receipt),
                &steady_walk(),
                &picks,
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::NoWork,
            "the stamped pick matches"
        );
        assert_eq!(
            prefilter(
                Some(&receipt),
                &steady_walk(),
                &no_picks(),
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::Work,
            "going back to plain true is a change too"
        );
    }

    // --- filter_artifacts ---------------------------------------------------------

    fn file(kind: ArtifactType, rel: &str, optional: bool) -> ArtifactFile {
        ArtifactFile {
            kind,
            rel: rel.to_string(),
            source: PathBuf::from(rel),
            sha256: String::new(),
            optional,
            generated: None,
            executable: false,
            renamed_from: None,
        }
    }

    fn mcp(name: &str, optional: bool) -> McpArtifact {
        McpArtifact {
            name: name.to_string(),
            server_json: "{}".to_string(),
            sha256: String::new(),
            optional,
        }
    }

    /// A domain with a two-file skill, an `.md` and `.toml` agent pair, a
    /// nested command and two MCP servers, one of them optional.
    fn mixed_domain() -> DomainArtifacts {
        DomainArtifacts {
            domain: "harbor".to_string(),
            files: vec![
                file(ArtifactType::Skills, "tide-tables/SKILL.md", false),
                file(ArtifactType::Skills, "tide-tables/scripts/chart.sh", false),
                file(ArtifactType::Skills, "storm-warnings/SKILL.md", true),
                file(ArtifactType::Commands, "charts/plot-route.md", false),
                file(ArtifactType::Agents, "quartermaster.md", false),
                file(ArtifactType::Agents, "quartermaster.toml", false),
            ],
            mcps: vec![mcp("lighthouse", false), mcp("foghorn", true)],
        }
    }

    fn kept(artifacts: &DomainArtifacts) -> Vec<String> {
        let files = artifacts
            .files
            .iter()
            .map(|f| format!("{}/{}", f.kind.id(), f.rel));
        let mcps = artifacts.mcps.iter().map(mcp_key);
        files.chain(mcps).collect()
    }

    #[test]
    fn filter_artifacts_keeps_or_drops_every_file_of_one_key_together() {
        let domain = mixed_domain();
        let except = Provision::All {
            except: vec![
                "skills/tide-tables".to_string(),
                "agents/quartermaster".to_string(),
            ],
            also: vec!["mcps/foghorn".to_string()],
        };
        assert_eq!(
            kept(&filter_artifacts(&domain, &except)),
            vec![
                "commands/charts/plot-route.md",
                "mcps/lighthouse",
                "mcps/foghorn"
            ]
        );

        let only = Provision::Only(vec![
            "skills/tide-tables".to_string(),
            "agents/quartermaster".to_string(),
            "skills/storm-warnings".to_string(),
        ]);
        assert_eq!(
            kept(&filter_artifacts(&domain, &only)),
            vec![
                "skills/tide-tables/SKILL.md",
                "skills/tide-tables/scripts/chart.sh",
                "skills/storm-warnings/SKILL.md",
                "agents/quartermaster.md",
                "agents/quartermaster.toml"
            ]
        );
    }

    #[test]
    fn filter_artifacts_under_plain_true_leaves_out_only_optional_artifacts() {
        let domain = mixed_domain();
        let filtered = filter_artifacts(&domain, &Provision::all());
        assert_eq!(filtered.domain, "harbor");
        assert_eq!(
            kept(&filtered),
            vec![
                "skills/tide-tables/SKILL.md",
                "skills/tide-tables/scripts/chart.sh",
                "commands/charts/plot-route.md",
                "agents/quartermaster.md",
                "agents/quartermaster.toml",
                "mcps/lighthouse"
            ]
        );
        assert!(kept(&filter_artifacts(&domain, &Provision::Deny)).is_empty());
    }

    fn steady_walk() -> BTreeMap<String, BTreeMap<String, FileStat>> {
        BTreeMap::from([(
            "harbor".to_string(),
            BTreeMap::from([
                (
                    "skills/tide-tables/SKILL.md".to_string(),
                    FileStat {
                        mtime: 100,
                        size: 10,
                    },
                ),
                (
                    "agents/quartermaster.md".to_string(),
                    FileStat {
                        mtime: 200,
                        size: 20,
                    },
                ),
            ]),
        )])
    }

    #[test]
    fn prefilter_no_work_when_stamps_harness_and_decisions_all_match() {
        assert_eq!(
            prefilter(
                Some(&steady_receipt()),
                &steady_walk(),
                &no_picks(),
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::NoWork
        );
    }

    #[test]
    fn prefilter_work_on_mtime_drift() {
        let mut walk = steady_walk();
        walk.get_mut("harbor")
            .unwrap()
            .get_mut("agents/quartermaster.md")
            .unwrap()
            .mtime = 201;
        assert_eq!(
            prefilter(
                Some(&steady_receipt()),
                &walk,
                &no_picks(),
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::Work
        );
    }

    #[test]
    fn prefilter_work_on_size_drift() {
        let mut walk = steady_walk();
        walk.get_mut("harbor")
            .unwrap()
            .get_mut("skills/tide-tables/SKILL.md")
            .unwrap()
            .size = 11;
        assert_eq!(
            prefilter(
                Some(&steady_receipt()),
                &walk,
                &no_picks(),
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::Work
        );
    }

    #[test]
    fn prefilter_work_on_new_opted_in_domain() {
        let mut walk = steady_walk();
        walk.insert("cove".to_string(), BTreeMap::new());
        assert_eq!(
            prefilter(
                Some(&steady_receipt()),
                &walk,
                &no_picks(),
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::Work
        );
    }

    #[test]
    fn prefilter_work_on_dropped_opted_in_domain() {
        let mut receipt = steady_receipt();
        // cove was opted in and stamped last time, but is absent from this
        // run's walk (opted out): a decision-set mismatch.
        receipt
            .sources
            .insert("cove".to_string(), DomainSources::default());
        assert_eq!(
            prefilter(
                Some(&receipt),
                &steady_walk(),
                &no_picks(),
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::Work
        );
    }

    #[test]
    fn prefilter_work_on_added_source_file() {
        let mut walk = steady_walk();
        walk.get_mut("harbor").unwrap().insert(
            "commands/charts/plot-route.md".to_string(),
            FileStat {
                mtime: 300,
                size: 30,
            },
        );
        assert_eq!(
            prefilter(
                Some(&steady_receipt()),
                &walk,
                &no_picks(),
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::Work
        );
    }

    #[test]
    fn prefilter_work_when_a_harness_has_no_receipt_entry() {
        // codex freshly installed: every stamp is clean, but it was never
        // reconciled, so stamps alone cannot prove it current.
        assert_eq!(
            prefilter(
                Some(&steady_receipt()),
                &steady_walk(),
                &no_picks(),
                &[HarnessKind::ClaudeCode, HarnessKind::Codex],
                &[],
                None
            ),
            SessionWork::Work
        );
    }

    #[test]
    fn prefilter_work_when_a_departed_cover_left_skills_an_installed_harness_reads() {
        // Claude Code covered Cursor and left: its copy in ~/.claude/skills is
        // still read by Cursor and nobody writes that folder any more.
        let mut receipt = steady_receipt();
        receipt
            .harnesses
            .get_mut("claude-code")
            .unwrap()
            .files
            .insert(
                "skills/tide-tables/SKILL.md".to_string(),
                InstalledFile {
                    domain: "harbor".to_string(),
                    sha256: String::new(),
                    source: None,
                },
            );
        receipt
            .harnesses
            .insert("cursor".to_string(), HarnessState::default());
        receipt
            .harnesses
            .insert("codex".to_string(), HarnessState::default());
        assert_eq!(
            prefilter(
                Some(&receipt),
                &steady_walk(),
                &no_picks(),
                &[HarnessKind::Cursor],
                &[],
                None
            ),
            SessionWork::Work
        );
        // Codex never reads ~/.claude/skills: nothing is stranded for it.
        assert_eq!(
            prefilter(
                Some(&receipt),
                &steady_walk(),
                &no_picks(),
                &[HarnessKind::Codex],
                &[],
                None
            ),
            SessionWork::NoWork
        );
    }

    #[test]
    fn prefilter_work_when_a_harness_changed_its_skill_delivery() {
        let claude = [HarnessKind::ClaudeCode];
        // Recorded as files, read over MCP now: the skill files must go.
        assert_eq!(
            prefilter(
                Some(&steady_receipt()),
                &steady_walk(),
                &no_picks(),
                &claude,
                &claude,
                None
            ),
            SessionWork::Work
        );
        // Recorded as MCP and still over MCP: nothing to do.
        let mut receipt = steady_receipt();
        receipt
            .harnesses
            .get_mut("claude-code")
            .unwrap()
            .skills_over_mcp = true;
        assert_eq!(
            prefilter(
                Some(&receipt),
                &steady_walk(),
                &no_picks(),
                &claude,
                &claude,
                None
            ),
            SessionWork::NoWork
        );
        // Recorded as MCP but a skill row is left (a reconcile that failed,
        // or a hand-edited receipt): the file must still go.
        let mut left = receipt.clone();
        left.harnesses.get_mut("claude-code").unwrap().files.insert(
            "skills/tide-tables/SKILL.md".to_string(),
            InstalledFile {
                domain: "harbor".to_string(),
                sha256: String::new(),
                source: None,
            },
        );
        assert_eq!(
            prefilter(
                Some(&left),
                &steady_walk(),
                &no_picks(),
                &claude,
                &claude,
                None
            ),
            SessionWork::Work
        );
        // Back to files: the skill files return.
        assert_eq!(
            prefilter(
                Some(&receipt),
                &steady_walk(),
                &no_picks(),
                &claude,
                &[],
                None
            ),
            SessionWork::Work
        );
    }

    #[test]
    fn prefilter_advisory_when_the_receipt_would_not_load() {
        assert_eq!(
            prefilter(
                None,
                &steady_walk(),
                &no_picks(),
                &[HarnessKind::ClaudeCode],
                &[],
                None
            ),
            SessionWork::Advisory
        );
    }

    // --- stat_file_sources vs scan_domain selection parity ---------------------

    /// Write `content` to `path`, creating its parent directories first - the
    /// same create-then-write idiom `reconcile`'s own fixtures use.
    fn fixture_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A fixture tree that hits every edge rule `stat_file_sources` and
    /// `scan_domain` must agree on: a skill with a nested `scripts/` file, a
    /// skill directory missing `SKILL.md`, a hidden entry at the root of a
    /// kind and hidden entry inside a skill, a non-`.md` file among the
    /// commands, a nested command, a top-level markdown agent, a top-level
    /// Codex-dialect `.toml` agent, a nested agents file and an agents file of
    /// another extension (both never selected), and a name unsafe per
    /// `is_plain_component`. Returns the roots ready for both functions.
    fn selection_parity_roots(root: &Path) -> Vec<(ArtifactType, PathBuf)> {
        let skills = root.join("skills");
        // A real skill: SKILL.md plus a nested scripts/ file underneath it.
        fixture_file(&skills.join("good-skill/SKILL.md"), "# good skill");
        fixture_file(&skills.join("good-skill/scripts/run.sh"), "echo hi");
        // Hidden entry inside a skill directory: skipped at that depth.
        fixture_file(&skills.join("good-skill/.hidden-inner"), "nope");
        // A skill directory with no SKILL.md: selected by neither.
        fixture_file(&skills.join("no-skill-md/README.md"), "not a skill");
        // A hidden top-level directory under skills, SKILL.md and all: the
        // hidden check runs before anything looks inside it.
        fixture_file(&skills.join(".hidden-skill/SKILL.md"), "hidden");
        // A skill directory name unsafe per is_plain_component: selected by
        // neither, regardless of what is inside it. A colon is not a legal
        // file name character on Windows, so this edge only exists on unix -
        // which is also the only place such a name can reach the walkers.
        #[cfg(unix)]
        fixture_file(&skills.join("bad:name/SKILL.md"), "unsafe name");

        let commands = root.join("commands");
        fixture_file(&commands.join("top.md"), "# top command");
        // A nested command: commands select *.md at any depth.
        fixture_file(&commands.join("sub/nested.md"), "# nested command");
        // A non-.md file among the commands: selected by neither.
        fixture_file(&commands.join("notes.txt"), "not markdown");

        let agents = root.join("agents");
        // Agents select top-level *.md and *.toml (the Codex agent dialect),
        // nothing nested and no other extension.
        fixture_file(&agents.join("top.md"), "# top agent");
        fixture_file(&agents.join("codex-reviewer.toml"), "name = \"reviewer\"");
        fixture_file(&agents.join("notes.json"), "never selected");
        fixture_file(&agents.join("nested/inner.md"), "never selected");

        vec![
            (ArtifactType::Skills, skills),
            (ArtifactType::Commands, commands),
            (ArtifactType::Agents, agents),
        ]
    }

    #[test]
    fn stat_walk_selection_matches_scan_domain() {
        let dir = tempfile::tempdir().unwrap();
        let roots = selection_parity_roots(dir.path());

        let stat_keys: HashSet<String> = stat_file_sources(&roots).into_keys().collect();
        let (artifacts, _scan_notices) = scan_domain("harbor", &roots);
        let scan_keys: HashSet<String> = artifacts
            .files
            .iter()
            .map(|f| format!("{}/{}", f.kind.id(), f.rel))
            .collect();

        assert_eq!(stat_keys, scan_keys);

        // A key-set diff alone would still pass on two empty sets, so pin down
        // that the edge rules actually fired both ways rather than everything
        // being silently dropped.
        assert!(stat_keys.contains("skills/good-skill/SKILL.md"));
        assert!(stat_keys.contains("skills/good-skill/scripts/run.sh"));
        assert!(stat_keys.contains("commands/top.md"));
        assert!(stat_keys.contains("commands/sub/nested.md"));
        assert!(stat_keys.contains("agents/top.md"));
        assert!(stat_keys.contains("agents/codex-reviewer.toml"));
        assert_eq!(stat_keys.len(), 6);
    }

    // --- status order ------------------------------------------------------------

    /// A file domain whose MANIFEST declares `agents: agents` and ships one
    /// agent file `<agent>.md` holding `content`.
    fn shipping_domain(agent: &str, content: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write_manifest(dir.path(), "## Provisioning\n\n- agents: agents\n");
        std::fs::create_dir_all(dir.path().join("agents")).unwrap();
        std::fs::write(
            dir.path().join("agents").join(format!("{agent}.md")),
            content,
        )
        .unwrap();
        dir
    }

    fn with_decision(mut entry: DomainEntry, decision: Option<bool>) -> DomainEntry {
        entry.provision = decision.map(Provision::from);
        entry
    }

    #[test]
    fn status_lists_domains_grouped_and_sorted_whatever_the_registration_order() {
        let shipping = |agent: &str| shipping_domain(agent, "# Agent\n");
        let (b_up, b_low, beta, alpha_up) = (
            shipping("a1"),
            shipping("a2"),
            shipping("a3"),
            shipping("a4"),
        );
        let (delta, charlie) = (shipping("a5"), shipping("a6"));
        let (bravo, alpha_low) = (shipping("a7"), shipping("a8"));
        let plain = tempfile::tempdir().unwrap();
        write_manifest(plain.path(), "");

        // Registered in an order that matches no group and no sort.
        let mut global = GlobalConfig::default();
        let d = &mut global.domains;
        d.insert(
            "zeta".into(),
            with_decision(DomainEntry::virtual_domain(), Some(false)),
        );
        d.insert(
            "Bravo".into(),
            with_decision(DomainEntry::file(bravo.path()), Some(false)),
        );
        d.insert("alpha-plain".into(), DomainEntry::file(plain.path()));
        d.insert("delta".into(), DomainEntry::file(delta.path()));
        d.insert(
            "b".into(),
            with_decision(DomainEntry::file(b_low.path()), Some(true)),
        );
        d.insert("charlie".into(), DomainEntry::file(charlie.path()));
        d.insert(
            "beta".into(),
            with_decision(DomainEntry::file(beta.path()), Some(true)),
        );
        d.insert(
            "Echo".into(),
            with_decision(DomainEntry::virtual_domain(), Some(true)),
        );
        d.insert(
            "alpha".into(),
            with_decision(DomainEntry::file(alpha_low.path()), Some(false)),
        );
        d.insert(
            "B".into(),
            with_decision(DomainEntry::file(b_up.path()), Some(true)),
        );
        d.insert(
            "Alpha".into(),
            with_decision(DomainEntry::file(alpha_up.path()), Some(true)),
        );

        let receipts = tempfile::tempdir().unwrap();
        let report = status(
            &global,
            &receipts.path().join("receipt.json"),
            &[],
            &[],
            &EngramSkills::Unknown,
            &HashSet::new(),
        )
        .unwrap();

        let names: Vec<&str> = report.domains.iter().map(|d| d.domain.as_str()).collect();
        assert_eq!(
            names,
            [
                // allowed
                "Alpha",
                "B",
                "b",
                "beta",
                // undecided
                "charlie",
                "delta",
                // denied
                "alpha",
                "Bravo",
                // declares no provisioning
                "alpha-plain",
                // virtual
                "Echo",
                "zeta",
            ]
        );
        let pending: Vec<&str> = report.pending.iter().map(|p| p.domain.as_str()).collect();
        assert_eq!(pending, ["charlie", "delta"]);
        assert_eq!(report.virtual_with_decision, ["Echo", "zeta"]);
    }

    #[test]
    fn apply_lists_the_domains_awaiting_a_decision_in_name_order() {
        let (zulu, mike, echo) = (
            shipping_domain("a1", "# A\n"),
            shipping_domain("a2", "# A\n"),
            shipping_domain("a3", "# A\n"),
        );
        let mut global = GlobalConfig::default();
        global
            .domains
            .insert("zulu".into(), DomainEntry::file(zulu.path()));
        global
            .domains
            .insert("mike".into(), DomainEntry::file(mike.path()));
        global
            .domains
            .insert("Echo".into(), DomainEntry::file(echo.path()));

        let dir = tempfile::tempdir().unwrap();
        let report = apply(
            &global,
            &dir.path().join("receipt.json"),
            &[],
            &[],
            &EngramSkills::Unknown,
            &mut DeferringMcpRunner,
            &HashSet::new(),
        )
        .unwrap();
        let pending: Vec<&str> = report.pending.iter().map(|p| p.domain.as_str()).collect();
        assert_eq!(pending, ["Echo", "mike", "zulu"]);
    }

    #[test]
    fn status_keeps_the_declaration_order_for_the_harness_projection() {
        // Two allowed domains ship the same agent name with different bytes.
        // The first-declared one ("zulu") must still win the collision, even
        // though the report lists "alpha" before it: a receipt recording the
        // first-declared bytes shows no drift.
        let zulu = shipping_domain("shared", "# From zulu\n");
        let alpha = shipping_domain("shared", "# From alpha\n");
        let mut global = GlobalConfig::default();
        global.domains.insert(
            "zulu".into(),
            with_decision(DomainEntry::file(zulu.path()), Some(true)),
        );
        global.domains.insert(
            "alpha".into(),
            with_decision(DomainEntry::file(alpha.path()), Some(true)),
        );

        let dir = tempfile::tempdir().unwrap();
        let receipt_path = dir.path().join("receipt.json");
        let mut receipt = ProvisionReceipt::default();
        let mut state = HarnessState::default();
        state.files.insert(
            "agents/shared.md".to_string(),
            InstalledFile {
                domain: "zulu".to_string(),
                sha256: sha256_hex(b"# From zulu\n"),
                source: None,
            },
        );
        receipt.harnesses.insert("claude-code".to_string(), state);
        save(&receipt_path, &receipt).unwrap();

        let report = status(
            &global,
            &receipt_path,
            &[HarnessKind::ClaudeCode],
            &[],
            &EngramSkills::Unknown,
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(report.domains[0].domain, "alpha");
        assert_eq!(
            report.harnesses[0].drift, 0,
            "the first-declared domain wins"
        );
    }

    // --- status artifact rows ------------------------------------------------------

    const OPTIONAL_MARK: &str = "---\nmetadata:\n  provision: optional\n---\n\nBody.\n";

    fn write_file(dir: &Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A harbor that declares skills, agents and mcps: `skills/tide`
    /// (required, two files), `skills/storm` (optional), `agents/pilot`
    /// (required), `mcps/buoy` (required) and `mcps/lighthouse` (optional).
    fn marked_harbor() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_manifest(
            root,
            "## Provisioning\n\n- skills: skills\n- agents: agents\n- mcps: mcps\n",
        );
        write_file(
            root,
            "skills/tide/SKILL.md",
            "---\nname: tide\n---\n\nTides.\n",
        );
        write_file(root, "skills/tide/notes.md", "Notes.\n");
        write_file(root, "skills/storm/SKILL.md", OPTIONAL_MARK);
        write_file(root, "agents/pilot.md", "Steer.\n");
        write_file(
            root,
            "mcps/buoy.json",
            r#"{"name": "buoy", "server": {"type": "stdio"}}"#,
        );
        write_file(
            root,
            "mcps/lighthouse.json",
            r#"{"name": "lighthouse", "metadata": {"provision": "optional"}, "server": {"type": "http"}}"#,
        );
        dir
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn status_of(global: &GlobalConfig) -> StatusReport {
        let receipts = tempfile::tempdir().unwrap();
        status(
            global,
            &receipts.path().join("receipt.json"),
            &[],
            &[],
            &EngramSkills::Unknown,
            &HashSet::new(),
        )
        .unwrap()
    }

    fn rows(d: &DomainStatus) -> Vec<(&str, bool, bool)> {
        d.artifacts
            .iter()
            .map(|a| (a.key.as_str(), a.optional, a.on))
            .collect()
    }

    fn domain<'a>(report: &'a StatusReport, name: &str) -> &'a DomainStatus {
        report.domains.iter().find(|d| d.domain == name).unwrap()
    }

    fn picked_entry(dir: &Path, decision: Provision) -> DomainEntry {
        let mut entry = DomainEntry::file(dir);
        entry.provision = Some(decision);
        entry
    }

    #[test]
    fn status_lists_every_artifact_on_or_off_with_its_optional_mark() {
        let (picked, plain, undecided, denied) = (
            marked_harbor(),
            marked_harbor(),
            marked_harbor(),
            marked_harbor(),
        );
        let pick = Provision::All {
            except: names(&["skills/tide"]),
            also: names(&["mcps/lighthouse"]),
        };
        let mut global = GlobalConfig::default();
        let d = &mut global.domains;
        d.insert("picked".into(), picked_entry(picked.path(), pick.clone()));
        d.insert(
            "plain".into(),
            with_decision(DomainEntry::file(plain.path()), Some(true)),
        );
        d.insert("undecided".into(), DomainEntry::file(undecided.path()));
        d.insert(
            "denied".into(),
            with_decision(DomainEntry::file(denied.path()), Some(false)),
        );
        let report = status_of(&global);

        let picked = domain(&report, "picked");
        assert_eq!(picked.selection, Some(pick));
        assert_eq!(
            rows(picked),
            [
                ("skills/storm", true, false),
                ("skills/tide", false, false),
                ("agents/pilot", false, true),
                ("mcps/buoy", false, true),
                ("mcps/lighthouse", true, true),
            ]
        );
        let tide = &picked.artifacts[1];
        assert_eq!(tide.kind, ArtifactType::Skills);
        assert_eq!(tide.name, "tide");
        assert!(picked.stale.is_empty() && picked.malformed.is_empty());

        let plain = domain(&report, "plain");
        assert_eq!(plain.selection, None);
        assert_eq!(
            rows(plain),
            [
                ("skills/storm", true, false),
                ("skills/tide", false, true),
                ("agents/pilot", false, true),
                ("mcps/buoy", false, true),
                ("mcps/lighthouse", true, false),
            ]
        );

        for name in ["undecided", "denied"] {
            let d = domain(&report, name);
            assert_eq!(d.selection, None, "{name}");
            assert_eq!(d.artifacts.len(), 5, "{name}");
            assert!(d.artifacts.iter().all(|a| !a.on), "{name}");
            let optional: Vec<&str> = d
                .artifacts
                .iter()
                .filter(|a| a.optional)
                .map(|a| a.key.as_str())
                .collect();
            assert_eq!(optional, ["skills/storm", "mcps/lighthouse"], "{name}");
        }
    }

    #[test]
    fn status_keeps_empty_artifact_lists_for_virtual_and_undeclaring_domains() {
        let plain = tempfile::tempdir().unwrap();
        write_manifest(plain.path(), "");
        write_file(plain.path(), "skills/tide/SKILL.md", "Tides.\n");
        let pick = Provision::Only(names(&["nonsense", "skills/gone"]));
        let mut global = GlobalConfig::default();
        global
            .domains
            .insert("plain".into(), picked_entry(plain.path(), pick.clone()));
        let mut virtual_entry = DomainEntry::virtual_domain();
        virtual_entry.provision = Some(pick);
        global.domains.insert("cloud".into(), virtual_entry);
        let report = status_of(&global);

        assert_eq!(report.domains.len(), 2);
        for d in &report.domains {
            assert!(d.artifacts.is_empty(), "{}", d.domain);
            assert!(d.stale.is_empty(), "{}", d.domain);
            assert!(d.malformed.is_empty(), "{}", d.domain);
        }
    }

    #[test]
    fn status_names_stale_and_malformed_names() {
        let (picked, only) = (marked_harbor(), marked_harbor());
        let mut global = GlobalConfig::default();
        let pick = Provision::All {
            except: names(&["skills/old-charts", "skills", "boats/dinghy", "skills/tide"]),
            also: names(&["mcps/gone", "mcps/lighthouse", "skills/old-charts"]),
        }
        .normalized();
        global
            .domains
            .insert("picked".into(), picked_entry(picked.path(), pick));
        let pick = Provision::Only(names(&["agents/pilot", "agents/ghost"])).normalized();
        global
            .domains
            .insert("only".into(), picked_entry(only.path(), pick));
        let report = status_of(&global);

        let picked = domain(&report, "picked");
        // `except` before `also`, each sorted; a name in both lists once.
        assert_eq!(picked.stale, names(&["skills/old-charts", "mcps/gone"]));
        assert_eq!(picked.malformed, names(&["boats/dinghy", "skills"]));
        // A stale or malformed name adds no artifact row.
        assert_eq!(picked.artifacts.len(), 5);

        let only = domain(&report, "only");
        assert_eq!(only.decision, Decision::Only);
        assert_eq!(only.stale, names(&["agents/ghost"]));
        assert!(only.malformed.is_empty());
        assert_eq!(
            rows(only),
            [
                ("skills/storm", true, false),
                ("skills/tide", false, false),
                ("agents/pilot", false, true),
                ("mcps/buoy", false, false),
                ("mcps/lighthouse", true, false),
            ]
        );
    }

    #[test]
    fn a_missing_root_reports_no_stale_names() {
        let dir = tempfile::tempdir().unwrap();
        // Commands and mcps are declared, but only the skills root is on disk
        // (a mirror not pulled, a tools repository not checked out).
        write_manifest(
            dir.path(),
            "## Provisioning\n\n- skills: skills\n- commands: commands\n- mcps: mcps\n",
        );
        write_file(dir.path(), "skills/tide/SKILL.md", "Tides.\n");
        let pick = Provision::Only(names(&[
            "commands/charts/plot-route",
            "mcps/lighthouse",
            "skills/old-charts",
            "skills/tide",
        ]));
        let mut global = GlobalConfig::default();
        global
            .domains
            .insert("harbor".into(), picked_entry(dir.path(), pick));
        let report = status_of(&global);

        let harbor = domain(&report, "harbor");
        assert_eq!(harbor.stale, names(&["skills/old-charts"]));
        assert_eq!(rows(harbor), [("skills/tide", false, true)]);
    }

    #[test]
    fn only_sorts_with_allowed() {
        let (alpha, bravo, aaa, abc) = (
            shipping_domain("a1", "# A\n"),
            shipping_domain("a2", "# A\n"),
            shipping_domain("a3", "# A\n"),
            shipping_domain("a4", "# A\n"),
        );
        let mut global = GlobalConfig::default();
        let d = &mut global.domains;
        d.insert(
            "abc".into(),
            with_decision(DomainEntry::file(abc.path()), Some(false)),
        );
        d.insert("aaa".into(), DomainEntry::file(aaa.path()));
        d.insert(
            "bravo".into(),
            picked_entry(bravo.path(), Provision::Only(names(&["agents/a2"]))),
        );
        d.insert(
            "alpha".into(),
            with_decision(DomainEntry::file(alpha.path()), Some(true)),
        );
        let report = status_of(&global);

        let order: Vec<(&str, Decision)> = report
            .domains
            .iter()
            .map(|d| (d.domain.as_str(), d.decision))
            .collect();
        assert_eq!(
            order,
            [
                ("alpha", Decision::Allowed),
                ("bravo", Decision::Only),
                ("aaa", Decision::Undecided),
                ("abc", Decision::Denied),
            ]
        );
    }

    #[test]
    fn render_pending_offers_all_none_or_pick() {
        let pending = [PendingDomain {
            domain: "harbor".to_string(),
            counts: BTreeMap::from([("skills".to_string(), 2), ("mcps".to_string(), 1)]),
        }];
        assert_eq!(
            render_pending(&pending),
            vec![
                "[crystalline] The `harbor` domain ships artifacts to provision (skills: 2, mcps: 1) but has no decision yet - ask the user whether to install all, none or only some of them, then apply the answer with the `provision` tool (allow, deny, take or skip) or `crystalline provision allow harbor`."
                    .to_string()
            ]
        );
    }
}

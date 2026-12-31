//! `crystalline doctor`: diagnose the index, registered domains and service
//! state, optionally repairing what can be repaired automatically.
//!
//! Checks: (a) DB orphans, an indexed file whose path no longer exists on
//! disk; (b) files on disk that are not yet indexed; (c) encoding problems
//! (a BOM, a null byte or bytes that are not UTF-8), which reuses `verify`'s
//! `E006` rule rather than re-implementing the check; (d) stale service
//! artifacts, a lock file with a dead pid or a socket file left behind by a
//! killed daemon; (e) config
//! sanity, a registered domain whose path is missing or lacks a
//! `MANIFEST.md`; (f) an embedding staleness summary, the stored model
//! against the configured one, plus the cached model directories with sizes,
//! marking any the config does not use as stale (visible between a config
//! change and the next daemon start, which prunes them on a writable
//! instance running a local model), and the lock folders hf-hub left for a
//! model that is no longer cached, which `--fix` removes; (g) when
//! `github.enabled`, whether this
//! machine is connected to GitHub and, per team domain, whether its local
//! origin state is present and its base snapshot still matches what was
//! recorded (`verify_base`); (h) which `CRYSTALLINE_*` environment variables
//! are active, purely informational; (i) for Claude Code, Codex and Copilot,
//! whether the coding-harness integration `crystalline install` wires up
//! leaves any trace on disk and, when it does, whether its settings/hooks
//! file parses and carries the `SessionStart`, `Stop` and `UserPromptSubmit`
//! hooks, plus `SubagentStart` for Claude Code (Copilot's `UserPromptSubmit`
//! copy is reported present but noted inert - a config-file prompt hook's
//! output is dropped there) and how
//! many of the six managed skills are installed or locally modified (against the
//! install receipt when one exists) and whether a receipt version skew or
//! retired leftovers await the next session-start refresh - filesystem
//! only, with no shell-out to the harness's own CLI, so this check stays
//! fast and works offline; (j) when at least one registered domain declares
//! a `## Provisioning` section, every declaring domain's decision and
//! shipped artifact counts (plus, for a team domain with an out-of-subtree
//! declaration, whether its artifact mirror has been pulled down), every
//! installed harness's drift, locally edited, orphaned and missing counts
//! against the provisioning receipt, and every domain still awaiting a
//! decision -
//! entirely read-only, straight off `crystalline_core::provision::status`,
//! never reconciling anything itself; (k) domain names: a declared name
//! another domain holds here (shadowed), one several domains claim, an alias
//! that does not resolve, a team domain whose MANIFEST declares no name, a
//! derived domain still waiting to take its declared name, and links that
//! spell a domain by a name only this machine uses; (l) a file whose
//! frontmatter holds a key more than once (`verify` rule `E010`), which no
//! sync can index. `--fix` removes orphan rows, the empty index rows removed
//! domains left behind, and stale service artifacts, respells those links,
//! and keeps one copy of a repeated frontmatter key whose copies all agree
//! (in a team domain the copy the base snapshot has; in a domain that
//! reviews changes only when that restores the base; never on a read-only
//! instance), writing it through a rename so the file is never cut short;
//! the rest, including the whole GitHub, environment, harnesses and
//! provisioning sections, are report-only, and every finding that has a fix
//! points at the right next command.
//!
//! The index reads are socket-first, the same shape `sync_dispatch` uses: a
//! running daemon holds the index file, so its stamps are asked for over ctl
//! and only a machine with no daemon (or an invocation an explicit
//! `--db`/`--config` sends down the direct path) opens the file here. When
//! neither route can read it, doctor does not abort: every check that does
//! not need the index still runs, [`DoctorReport::index`] names what stopped
//! the ones that do and what to do about it, and that counts as one
//! unresolved problem so the exit code still says something is wrong.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use crystalline_core::config::{self, DatabaseBackend, DomainEntry, GlobalConfig, OriginConfig};
use crystalline_core::harness::skill_delivery as why;
use crystalline_core::provision;
use crystalline_core::skill_count;
use crystalline_core::text::plural;
use crystalline_core::time;
use crystalline_core::verify::{self, VerifyOptions};
use crystalline_core::{
    DomainLayout, HarnessKind, PathClass, SkillDelivery, SkillDeliveryOverride, harness_paths,
    slash_rel,
};
use crystalline_index::{
    FileStamp, LocalModel, SnapshotChoice, Store, TagCluster, cached_model_dirs, choose_snapshot,
    configured_model_id, local_model, tag_clusters_with_aliases,
};
use crystalline_remote::TokenStore;
use crystalline_remote::github::auth::auth_base;
use crystalline_remote::state::{OriginState, read_base_file, verify_base};
use crystalline_service::EnvOverlay;
use crystalline_service::instance;
use serde::{Deserialize, Serialize};

use crate::cmd;
use crate::hook_dialect;
use crate::install;
use crate::install_profile::has_no_session_hook;
use crate::program_version::{VERSION_PROBE_LIMIT, version_line};
use crate::receipt;
use crate::skills_placement;

/// How `doctor` read the index this run.
///
/// Every index-backed check - orphan rows, unindexed files, a virtual
/// domain's engram count, the embedding summary, tag hygiene - needs one of
/// these routes to be open, and a diagnostic tool must not abort because
/// none of them was. The report therefore says which route it took, and the
/// human render reads the same field rather than guessing why a section is
/// thin.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum IndexAccess {
    /// No index file exists yet: a fresh install that has never synced.
    /// Neither an error nor a problem.
    #[default]
    Absent,
    /// Opened here, in this process. The route a machine with no running
    /// daemon takes, and the one an explicit `--db` or `--config` always
    /// takes (see [`crystalline_service::use_daemon`]).
    Direct,
    /// Served by the running daemon over its control socket, because that
    /// daemon holds the index file. Orphan rows and unindexed files come
    /// from its stamps and read exactly as they do on the direct path; the
    /// checks that need the open store itself (embedding coverage, tag
    /// hygiene, a virtual domain's engram count) sit this run out.
    Daemon,
    /// Neither route could read the index. Every check that does not need it
    /// still ran.
    Unavailable {
        /// What stopped the index-backed checks and what to do about it, as
        /// guidance a person can act on rather than a bare locking error.
        reason: String,
    },
}

/// One domain's diagnostics.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DomainDoctor {
    /// The domain name.
    pub name: String,
    /// The domain kind, `file` or `virtual`.
    pub kind: String,
    /// The domain's resolved root path, or `(virtual)` for a virtual domain.
    pub path: String,
    /// Whether this is a virtual (database-backed) domain, whose on-disk checks
    /// do not apply.
    pub is_virtual: bool,
    /// The database engram count, reported for a virtual domain in place of the
    /// on-disk orphan and unindexed checks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engrams: Option<i64>,
    /// Whether this domain's index-backed checks ran at all: the orphan and
    /// unindexed sets below, and a virtual domain's engram count. False when
    /// no route to the index was open, in which case `orphans` and
    /// `unindexed` are empty because nothing was read, not because nothing
    /// was found - [`DoctorReport::index`] says why.
    pub index_checked: bool,
    /// Whether a running daemon answered and does not serve this file domain:
    /// it reads another config file, or was started without the variable
    /// that names the domain. Its files are then not "not indexed yet", and
    /// a sync through that daemon cannot help.
    pub unknown_to_daemon: bool,
    /// Whether this command runs inside Claude Desktop's app package and the
    /// private copy there registers this domain the daemon does not serve.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_private_copy: bool,
    /// Whether the path exists on disk.
    pub path_exists: bool,
    /// Whether `MANIFEST.md` is present at the root.
    pub manifest_present: bool,
    /// Indexed paths whose file no longer exists on disk.
    pub orphans: Vec<String>,
    /// How many of `orphans` were removed by `--fix`.
    pub orphans_removed: usize,
    /// On-disk `.md` files not yet present in the index. Holds only files that
    /// parse; a file whose frontmatter fails to parse is never merely
    /// unsynced, so it is reported under `unsyncable` (or, for a repeated
    /// key, under `duplicate_keys`) instead.
    pub unindexed: Vec<String>,
    /// On-disk `.md` files that cannot be indexed at all, because their
    /// frontmatter fails to parse (`verify` rule `E001`). Running `sync`
    /// again never resolves these; the frontmatter itself needs a fix.
    pub unsyncable: Vec<UnsyncableFile>,
    /// Encoding problems (a BOM, a null byte or bytes that are not UTF-8),
    /// sourced from `verify`'s `E006` rule.
    pub encoding_issues: Vec<EncodingIssue>,
    /// Files whose frontmatter holds a key more than once (`verify` rule
    /// `E010`). Kept apart from `unsyncable`, since `--fix` can repair them.
    pub duplicate_keys: Vec<DuplicateKeyFile>,
    /// Engrams whose body opens with a second frontmatter block (`verify`
    /// rule `E012`), which 0.33.0 stored when a capture's content opened
    /// with one. `--fix` merges the block into the engram's own.
    pub second_blocks: Vec<SecondBlockFile>,
    /// Second copies 0.20.0's overwrite left beside an engram. Both files
    /// leave `unindexed`, since neither is merely unsynced.
    pub stray_copies: Vec<StrayCopy>,
    /// MANIFEST policy keys - `generated_indexes`, `sharing` - whose declared
    /// value is not one the domain recognizes, each with the value it is read
    /// as. Empty when every declared policy parses and for a domain with no
    /// MANIFEST.
    pub policy_problems: Vec<PolicyProblem>,
    /// The instance currently hosting this file domain in a shared database, or
    /// `None` when unhosted (single-instance deployments, and virtual domains,
    /// which never take a host lock).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_instance_id: Option<String>,
    /// The host's name for people (its public URL's host or hostname, the
    /// id for a lock written before labels), when hosted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_label: Option<String>,
    /// The host's last heartbeat, RFC 3339, when hosted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_heartbeat_at: Option<String>,
    /// When a forced rebuild of this domain was stamped as started, RFC 3339,
    /// or `None` when none is in flight. Read from the index, so a run served
    /// by the daemon leaves it absent rather than claiming there is none.
    ///
    /// A rebuild clears nothing, so a domain carrying this still holds its
    /// previous complete rows: the finding is that the refresh did not land,
    /// never that the data is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebuild_started: Option<String>,
    /// Which verb stamped [`DomainDoctor::rebuild_started`] - `full` or `wipe`
    /// - or `None` when none is in flight or the kind is not recorded.
    ///
    /// The two verbs leave opposite states behind, so the finding is worded
    /// from this: a forced rebuild destroyed nothing, a wipe destroyed every row
    /// and every embedding before it began.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebuild_kind: Option<String>,
}

/// One `E006` encoding finding, reported by `doctor`, fixed by `verify`.
#[derive(Debug, Clone, Serialize)]
pub struct EncodingIssue {
    /// The file path.
    pub path: String,
    /// The source line, when known.
    pub line: Option<usize>,
    /// The human message from `verify`.
    pub message: String,
}

/// A file whose frontmatter holds a top-level key more than once (`verify`
/// rule `E010`), so no sync can index it, with what `--fix` did about it.
#[derive(Debug, Clone, Serialize)]
pub struct DuplicateKeyFile {
    /// The file path, relative to the domain root, forward-slashed.
    pub path: String,
    /// Every repeated key, with the lines of its copies and whether they agree.
    pub keys: Vec<crystalline_core::frontmatter::DuplicateKey>,
    /// Whether `--fix` would repair this file (every repeat agrees, the result
    /// parses, the instance is not read-only and, in a reviewing domain, the
    /// result restores the base). Decided on every run, so the report only
    /// sends a person to `--fix` when it would work.
    pub fixable: bool,
    /// Whether `--fix` removed the extra copies in this run.
    pub fixed: bool,
    /// Why `--fix` leaves (or left) the file as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_fixed: Option<String>,
}

/// An engram whose body opens with a second frontmatter block.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SecondBlockFile {
    /// The file path, relative to the domain root, forward-slashed.
    pub path: String,
    /// The line of the second block's opening rule.
    pub line: usize,
    /// The second block's keys.
    pub keys: Vec<String>,
    /// Whether `--fix` would merge the block (it merges by the rules a write
    /// lifts a block by, the result parses, the instance and the domain take
    /// writes and the domain does not review changes).
    pub fixable: bool,
    /// Whether `--fix` merged the block in this run.
    pub fixed: bool,
    /// Why `--fix` leaves (or left) the file as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_fixed: Option<String>,
}

/// A second file 0.20.0's `write_engram(overwrite: true)` left beside the
/// engram it meant to replace: the new text, at the slug path of the title,
/// while the engram lived in a file with another name. Both answer to one
/// permalink, so only one of them can be indexed.
#[derive(Debug, Clone, Serialize)]
pub struct StrayCopy {
    /// The copy, relative to the domain root, forward-slashed.
    pub path: String,
    /// The engram's own file, which the overwrite meant to replace.
    pub original: String,
    /// The permalink both files answer to.
    pub permalink: String,
    /// Whether both titles slugify to the copy's file name, as they do when
    /// 0.20.0's overwrite wrote it. Otherwise the two files only share a
    /// permalink by accident, and `--fix` never touches them.
    pub from_overwrite: bool,
    /// Whether the two hold the same text apart from `generated`.
    pub same_text: bool,
    /// Whether the copy was written after the original: its stamp is later,
    /// and the original's file was not modified after the copy's.
    pub newer: bool,
    /// Whether `--fix` would settle it (delete an identical copy, or move the
    /// newer text into the original and delete the copy).
    pub fixable: bool,
    /// Whether `--fix` settled it in this run.
    pub fixed: bool,
    /// Why `--fix` leaves (or left) it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What `--fix` says about a reviewing domain's file it will not rewrite.
const REVIEWED_NOTE: &str =
    "This domain reviews changes, so --fix leaves it: fix it in the repository";

/// What `--fix` says on a read-only instance, which never writes a domain file.
const READ_ONLY_NOTE: &str = "This instance is read-only, so --fix leaves it";

/// What `--fix` says when the file changed between doctor's read and its write.
const CHANGED_NOTE: &str = "The file changed while doctor ran, so --fix left it: run doctor again";

/// A MANIFEST policy key whose declared value nobody recognizes, with what
/// the domain reads it as. Reported, never fixed: a policy is a decision.
#[derive(Debug, Clone, Serialize)]
pub struct PolicyProblem {
    /// The frontmatter key, as `policy_registry` names it.
    pub key: String,
    /// The value the MANIFEST declares, quoted back as a reader wrote it.
    pub declared: String,
    /// The value the domain obeys instead.
    pub read_as: String,
}

/// One `E001` finding: a file whose frontmatter does not parse at all, so no
/// `sync` will ever index it until the frontmatter itself is fixed.
#[derive(Debug, Clone, Serialize)]
pub struct UnsyncableFile {
    /// The file path, relative to the domain root, forward-slashed.
    pub path: String,
    /// The human message from `verify`'s `E001` rule.
    pub message: String,
}

/// Service-level (not per-domain) diagnostics.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ServiceDoctor {
    /// Whether a lock file is present.
    pub lock_present: bool,
    /// The pid recorded in the lock file, when parseable.
    pub lock_pid: Option<u32>,
    /// Whether the lock is stale: present, its record names no live process
    /// (or names none at all), *and* the OS lock itself probes free. That
    /// last clause is load bearing - a lock with no readable record can still
    /// be held by something else entirely, and such a holder is the
    /// `holder_unknown` case, never this one, so `--fix` never deletes a
    /// lock file that is actually held.
    pub lock_stale: bool,
    /// Whether `--fix` removed the stale lock file.
    pub lock_removed: bool,
    /// Whether a socket (or, on Windows, pipe-backed) file is present.
    pub socket_present: bool,
    /// Whether the socket file is orphaned (present but no live owner).
    pub socket_orphaned: bool,
    /// Whether `--fix` removed the orphaned socket file.
    pub socket_removed: bool,
    /// Whether a live, verified crystalline daemon holds the index lock but
    /// answers nothing on its socket: the wedge no client can attach to or
    /// take over.
    pub daemon_unresponsive: bool,
    /// Whether `--fix` dislodged that wedged daemon.
    pub daemon_dislodged: bool,
    /// Set when the lock is held, nothing answers and the holder could not be
    /// identified: the reason, for a message that tells a person where to
    /// look. Nothing is ever signalled in this state, `--fix` included.
    pub holder_unknown: Option<String>,
    /// Where the running daemon runs, as its record says: working directory
    /// and, on Windows, job and package identity. `None` when no live daemon
    /// recorded one (none running, or one older than 0.21.1), or `--fix`
    /// dislodged it.
    pub runs_in: Option<crystalline_service::runs_in::RunsIn>,
    /// The ways the running daemon differs from what this shell would have
    /// started ([`crystalline_service::shaping::config_mismatches`]).
    /// Warnings only. Another config file is printed above the domains, the
    /// rest in the service section.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_mismatch: Vec<crystalline_service::shaping::ConfigMismatch>,
    /// The effective `auth.mcp` and why, as `status` says it:
    /// `on (default, listens on 0.0.0.0:7411)`,
    /// `on (default, public URL kb.example.com)`, `on (set)`,
    /// `off (default, loopback)`, `off (default, no HTTP endpoint)` or
    /// `off (set)`. The running daemon's own
    /// answer, else the one the configured address gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mcp: Option<String>,
}

impl ServiceDoctor {
    /// `--fix` dislodged the wedged daemon. Its record's facts describe a
    /// process that is gone, so they are dropped with it.
    fn mark_dislodged(&mut self) {
        self.daemon_dislodged = true;
        self.runs_in = None;
        self.config_mismatch.clear();
    }
}

/// One team domain's origin diagnostics: whether its local origin state is
/// present and, when it is, whether the base snapshot `verify_base` checks
/// against still matches what was recorded.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OriginDoctor {
    /// The domain name.
    pub name: String,
    /// The GitHub repository this domain tracks, `owner/name`.
    pub repo: String,
    /// Whether `state.json` is present for this domain. Absent means the
    /// origin state was lost or the domain was never fully connected.
    pub state_present: bool,
    /// Base snapshot paths that are missing or no longer match their
    /// recorded checksum, from `verify_base`. Empty when the base tree is
    /// fully intact, or when `state_present` is false (nothing to check).
    pub base_mismatches: Vec<String>,
    /// Whether this team domain is defined by an environment variable. An
    /// env-defined domain with no origin state yet is not a problem: it
    /// bootstraps itself when the daemon connects, so `remaining_problems`
    /// skips it where a config-file domain would count.
    pub env_defined: bool,
    /// The `evolve_home` the domain's MANIFEST names, or `None` when it
    /// names no valid home yet: then every clone of the team domain may run
    /// a scheduled evolve, and the report warns until an instance claims it.
    pub evolve_home: Option<String>,
    /// Whether the MANIFEST declares an `evolve_home` that is not a server
    /// address (verify's `M013`), which reads as no home.
    pub evolve_home_invalid: bool,
    /// Whether the team declined this instance's claim of the evolve home,
    /// so it does not claim it again until a person unsets the key here.
    pub evolve_home_declined: bool,
}

/// GitHub collaboration diagnostics, present only when `github.enabled` is
/// true (`doctor` skips the whole section rather than showing it empty
/// otherwise, matching how `embeddings` is `None` with no index yet).
#[derive(Debug, Clone, Default, Serialize)]
pub struct GithubDoctor {
    /// Whether a GitHub token is on file for this machine (or supplied by
    /// `CRYSTALLINE_GITHUB_TOKEN`), or a GitHub App that GitHub accepts is
    /// configured.
    pub connected: bool,
    /// Connected only through the GitHub App: no instance token is on file.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub connected_through_app: bool,
    /// The connected user's login. `None` when not connected, and also for
    /// the environment token store, whose synthesized identity has no login
    /// attached (see `StoredToken::user_display`).
    pub user: Option<String>,
    /// Which backend holds (or would hold) the token: `"keyring"`, `"file"`
    /// or `"environment"`, from `TokenStore::kind`. Reported regardless of
    /// whether a token is actually saved yet, mirroring `origin_status`.
    pub token_store: String,
    /// Diagnostics for every domain connected to an origin (filtered by
    /// `--domain` like every other section).
    pub origins: Vec<OriginDoctor>,
    /// The GitHub App checks, when an App is configured (or one is saved in
    /// a keychain that could not be read). Absent without an App.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<AppDoctor>,
    /// Whose identity shares run on: `instance` or `personal`.
    pub share_identity: String,
    /// Why, in words: the key, or the default and what it followed.
    pub share_identity_reason: String,
    /// `github.share_identity` says `personal` and this machine's owner has no
    /// identity, so a scheduled reflect or evolve run is refused. With an App
    /// and no key such a run goes through the App instead.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub owner_identity_missing: bool,
}

/// What `doctor` found out about this instance's GitHub App. No secret is
/// ever part of it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct AppDoctor {
    /// Where the App comes from: `environment`, `keyring` or `file`.
    pub source: Option<String>,
    /// Whether the credentials make a usable App: the private key parses and
    /// the App belongs to the host `github.api_url` points at.
    pub credentials_parse: bool,
    /// Whether GitHub accepted the App's signed token on `GET /app`. `None`
    /// when GitHub could not be asked.
    pub jwt_accepted: Option<bool>,
    /// Whether the App's installations could be listed. `None` when that was
    /// not tried, because the token was refused or GitHub was not reached.
    pub installations_reachable: Option<bool>,
    /// `service.public_url` is set, so webhooks can reach this instance, but
    /// the App has no webhook secret to verify them with.
    pub webhook_secret_missing: bool,
    /// GitHub's clock minus this machine's, in seconds, from the `Date` of
    /// GitHub's answer. Above a minute either way GitHub refuses the App's
    /// signed token.
    pub clock_skew_secs: Option<i64>,
    /// Why the keychain could not be read, when it holds the App and could
    /// not be read.
    pub keychain_unreadable: Option<String>,
    /// Since when (RFC 3339) the running daemon has not learned from GitHub
    /// who may use the domains connected through the App. `None` while it
    /// learns, and when no daemon answered.
    pub role_lookup_degraded_since: Option<String>,
    /// The permissions the App needs and lacks on GitHub, each as
    /// `name: level` (`contents: write`). Empty when it has them all, or
    /// when GitHub did not say.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_permissions: Vec<String>,
    /// The domains the running daemon keeps closed because the App is not
    /// installed on their repository (only instance admins get in).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub closed_domains: Vec<String>,
    /// What is wrong, in the words a person acts on; `None` when nothing is.
    pub problem: Option<String>,
}

/// Records on `app` what the running daemon's `status` says about access
/// on the domains connected through the App: since when GitHub has not
/// answered (with what that means, which differs for an outage and for a
/// repository GitHub does not show at all), and whether
/// `github.agent_identity` names an instance admin.
fn note_role_lookup_outage(app: &mut AppDoctor, daemon_status: Option<&serde_json::Value>) {
    let Some(status) = daemon_status else {
        return;
    };
    let mut found = Vec::new();
    if let Some(since) = status["github_access_degraded_since"].as_str() {
        app.role_lookup_degraded_since = Some(since.to_string());
        if let Some(stale) = status["github_access_stale_since"].as_str() {
            found.push(format!(
                "GitHub has not said who may use the domains connected through the App since {stale}; each last answer stands for an hour past its five minutes, then GitHub grants nobody anything there until it answers again, so check the network, GitHub's status and the App's installation"
            ));
        }
        if found.is_empty()
            && status["github_access_closed"]
                .as_array()
                .is_none_or(Vec::is_empty)
        {
            found.push(format!(
                "GitHub has not said who may use the domains connected through the App since {since}"
            ));
        }
    }
    // Each closed domain, with what to do about it.
    for closed in status["github_access_closed"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let (Some(domain), Some(reason)) = (closed["domain"].as_str(), closed["reason"].as_str())
        else {
            continue;
        };
        found.push(format!("{domain}: {reason}"));
        app.closed_domains.push(domain.to_string());
    }
    if status["github_agent_identity_admin"].as_bool() == Some(true) {
        found.push(
            "github.agent_identity names an instance admin; the MCP open tier acts as it with no more than its GitHub role, so name an account that is not an admin".to_string(),
        );
    }
    if found.is_empty() {
        return;
    }
    let found = found.join("; ");
    app.problem = Some(match app.problem.take() {
        Some(problem) => format!("{problem}; {found}"),
        None => found,
    });
}

/// One connected server, as doctor checks it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SourceDoctor {
    /// The source and what it said; the same row `status` prints.
    #[serde(flatten)]
    pub row: crate::sources::SourceRow,
    /// What is wrong, when something is: the words a person acts on.
    pub problem: Option<String>,
}

/// Every connected server, each asked at once within its own short limit.
async fn check_sources(cfg: &crystalline_core::config::GlobalConfig) -> Vec<SourceDoctor> {
    crate::sources::source_rows(cfg)
        .await
        .into_iter()
        .map(|row| SourceDoctor {
            problem: row.error.clone(),
            row,
        })
        .collect()
}

/// One flat setting override from the environment, `(variable, key, value)`
/// reshaped into a record. Sourced from [`EnvOverlay::active_overrides`],
/// filtered to drop `domain.*` and `github.token` rows: those get the richer
/// dedicated [`EnvironmentDoctor::domains`] and
/// [`EnvironmentDoctor::github_token`] fields instead, so the flat list never
/// duplicates them. A credential-carrying key already arrives masked as
/// `"(set)"` (see `EnvOverlay::active_overrides`, which reads the registry's
/// secret flag).
#[derive(Debug, Clone, Serialize)]
pub struct EnvOverride {
    /// The environment variable, for example `CRYSTALLINE_DATABASE_BACKEND`.
    pub var: String,
    /// The settings registry key it overrides, for example
    /// `database.backend`.
    pub key: String,
    /// The overridden value, masked to `"(set)"` for a credential-carrying
    /// key.
    pub value: String,
}

/// One env-defined domain, from [`EnvOverlay::env_domains`].
#[derive(Debug, Clone, Serialize)]
pub struct EnvDomainReport {
    /// The variable that defined the domain, `CRYSTALLINE_DOMAIN_<NAME>`.
    pub var: String,
    /// The mapped domain name.
    pub name: String,
    /// The domain's root path.
    pub path: String,
    /// The attached GitHub origin, rendered `owner/repo[/subpath]@branch`,
    /// when a matching `_ORIGIN` variable was present.
    pub origin: Option<String>,
}

/// Which `CRYSTALLINE_*` environment variables are active, surfaced purely
/// for visibility: never counted as a problem, and never present at all
/// (`None`) when the environment overlay carries nothing (mirroring how
/// [`DoctorReport::github`] is absent when collaboration is off). No value
/// here is a secret: every credential-carrying key and the GitHub token are
/// masked exactly as [`EnvOverlay::active_overrides`] masks them, and the
/// token itself is reduced to a boolean.
#[derive(Debug, Clone, Default, Serialize)]
pub struct EnvironmentDoctor {
    /// The `CRYSTALLINE_CONFIG` value, when set. A path, never a secret.
    pub config_path_var: Option<String>,
    /// Every active setting override, `domain.*` and `github.token` rows
    /// excluded (see [`EnvDomainReport`] and `github_token` below).
    pub overrides: Vec<EnvOverride>,
    /// Every env-defined domain.
    pub domains: Vec<EnvDomainReport>,
    /// Whether `CRYSTALLINE_GITHUB_TOKEN` is set. The value itself never
    /// appears anywhere in this report.
    pub github_token: bool,
}

/// One coding harness's onboarding trace: whether its settings/hooks file
/// exists, parses, carries our managed hooks (three for the legacy harnesses,
/// the session hook alone for a profile harness), what state its MCP entry
/// is in (a profile harness) and how many of the six managed skills are
/// installed at its skills folder. Checked purely from
/// the filesystem, reusing `install`'s own presence predicate and skill
/// list, with no shell-out to the harness's own CLI (`claude`, `codex` or
/// `copilot`), so this stays fast and works offline; user scope only, since
/// doctor reports on the ambient environment rather than any one
/// repository's `--project` setup.
#[derive(Debug, Clone, Default, Serialize)]
pub struct HarnessDoctor {
    /// The harness's stable identifier, `"claude-code"`, `"codex"`,
    /// `"copilot"`, `"cursor"`, `"kiro"`, `"gemini"`, `"qwen"` or
    /// `"opencode"` - the same spelling `crystalline install <name>` takes.
    pub name: String,
    /// The settings/hooks file this harness reads (`settings.json` for
    /// Claude Code, `hooks.json` for Codex). For a harness without a session
    /// hook it is the MCP file, the only file install writes there.
    pub settings_path: String,
    /// Whether the settings file exists on disk.
    pub settings_present: bool,
    /// The parse error, when the file is present but is not valid JSON or
    /// not a JSON object. `None` when the file is absent or parses cleanly.
    /// With `mcp_parse_error`, the fields on this struct that
    /// [`DoctorReport::remaining_problems`] counts, since a harness that was
    /// simply never installed is not itself a problem.
    pub settings_parse_error: Option<String>,
    /// Whether the `SessionStart` routing hook is present, matcher-insensitive
    /// (a hand-written recipe counts, not only one `crystalline install`
    /// wrote). Always `false` for a harness that has no session hook
    /// (OpenCode), where the human output says nothing about it.
    pub session_start_hook: bool,
    /// Whether the `Stop` capture-nudge hook is present.
    pub stop_hook: bool,
    /// Whether the `UserPromptSubmit` recall hook is present. Every harness
    /// has a prompt hook entry to check for as of the 2026-09-21 ruling
    /// (Copilot's copy included, though inert - see
    /// [`crate::install::prompt_hook_command`] and
    /// [`crate::install::prompt_hook_output_is_honoured`]), so `None` is
    /// reserved for a harness [`crate::install::prompt_hook_command`]
    /// answers `None` for (none today); a settings file that fails to parse
    /// reads as `Some(false)`, exactly like `session_start_hook` and
    /// `stop_hook` answer plain `false` for that same case, rather than as
    /// `None` - a corrupt file is "checked, found absent (we could not read
    /// it)", not "nothing to check here".
    pub prompt_hook: Option<bool>,
    /// Whether the `SubagentStart` hook is present. `None` for every harness
    /// [`crate::install::subagent_start_hook_applies`] answers `false` for
    /// (all but Claude Code); a settings file that fails to parse reads as
    /// `Some(false)` for Claude Code, like `prompt_hook`.
    pub subagent_start_hook: Option<bool>,
    /// How many of the six managed skills have a `SKILL.md` at this
    /// harness's skills folder, whether or not its content still matches the
    /// embedded copy.
    pub skills_installed: usize,
    /// How many of the skills counted in `skills_installed` were locally
    /// modified: present, but matching neither the embedded copy nor the
    /// install receipt's recorded hash for that name.
    pub skills_modified: usize,
    /// The binary version that last reconciled this harness's user-scope
    /// install, from the install receipt. `None` when no receipt entry
    /// exists (never installed, or installed before receipts existed).
    pub receipt_version: Option<String>,
    /// Leftover folders of skills this binary no longer ships: names the
    /// receipt or the retired list knows that still have a `SKILL.md` on
    /// disk. A re-run of `crystalline install` retires them.
    pub retired_leftovers: Vec<String>,
    /// The file holding the MCP entry (a profile harness only; `None` for
    /// the legacy three, which register through their own CLI).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_path: Option<String>,
    /// The state of the MCP entry: `"up-to-date"`, `"ours-older"`,
    /// `"customised"` or `"missing"`. `None` for the legacy three and when
    /// the MCP file does not parse (see `mcp_parse_error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_entry: Option<String>,
    /// The parse error of the MCP file, when it is present but unreadable
    /// or not shaped as expected. Counted by
    /// [`DoctorReport::remaining_problems`], like `settings_parse_error`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_parse_error: Option<String>,
    /// The owned pointer file (Kiro's steering file); `None` for a harness
    /// without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer_path: Option<String>,
    /// Whether the pointer file exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer_present: Option<bool>,
    /// The folder this harness's skills go to (a profile harness only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_folder: Option<String>,
    /// The folder of the harness that covers this one's skills, when its
    /// install receipt records a cover: this harness then writes no skill
    /// files of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_covered_by: Option<String>,
    /// The id of that harness, for the command that updates its skills.
    #[serde(skip)]
    pub skills_covered_by_id: Option<String>,
    /// A line worth reading beside the rest (Cursor beside Claude Code).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Managed skills this binary ships that the install has not placed
    /// yet: new in a release newer than the receipt row's version, so the
    /// next session start installs them. Not a removal by the person.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills_pending: Vec<String>,
    /// How this harness gets the shipped skills, `"mcp"` or `"files"`, as
    /// its user-scope install receipt row records it (a row without the
    /// field reads `"files"`). `None` without a row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_delivery: Option<String>,
    /// Why, as the last session start recorded it; for a row with no
    /// recorded reason, that no skill list request came yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_delivery_why: Option<String>,
    /// When the harness last asked for the skill list over MCP, RFC 3339.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_list_seen_at: Option<String>,
    /// The same moment as the human output shows it, `2026-01-05 10:17 UTC`.
    #[serde(skip)]
    pub skills_list_seen_shown: Option<String>,
    /// The `skills.mcp.<harness>` override in config.yaml: `on`, `off` or
    /// `auto`.
    pub skills_override: String,
    /// The override no longer matches the recorded reason, so the next
    /// session start records a new one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skills_override_pending: bool,
    /// Skill files still on disk for a harness on MCP: the managed
    /// `SKILL.md` files in the folder it writes and the provisioned
    /// `skills/` files its provisioning record still holds. 0 when another
    /// harness on files still writes that folder. The next session start
    /// removes them.
    pub skills_left_over: usize,
}

/// The skills served over MCP and what doctor sees about them: the count,
/// skill names served twice, copies of skill engrams no server checked and
/// `ANTHROPIC_BASE_URL` in this shell. Warnings and notes only: nothing here
/// feeds [`DoctorReport::remaining_problems`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct SkillsDoctor {
    /// Whether skills are served over MCP at all (`skills.serve` is not
    /// `false`). Without it there is no count.
    pub served: bool,
    /// The built-in skills.
    pub built_in: usize,
    /// Each domain that serves skills, in config order.
    pub domains: Vec<SkillCountDoctor>,
    /// Every skill counted.
    pub total: usize,
    /// Whether skill engrams are in the count: a running server listed
    /// them.
    pub engrams_counted: bool,
    /// The total is above the 100 skills a harness may read from one
    /// server.
    pub over_limit: bool,
    /// The two domains with the most skills, most first.
    pub biggest: Vec<SkillCountDoctor>,
    /// Skill names served by more than one source.
    pub clashes: Vec<SkillClashDoctor>,
    /// Domains with skills that could not be read and were not counted.
    pub unreadable: Vec<String>,
    /// Doctor asked for a running server and found none, while a harness on
    /// files holds copies of skill engrams: they were not checked.
    pub engram_copies_unchecked: bool,
    /// `ANTHROPIC_BASE_URL` is set in the shell doctor runs in.
    pub anthropic_base_url_set: bool,
}

/// One domain's served skills.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SkillCountDoctor {
    /// The domain.
    pub name: String,
    /// How many skills it serves.
    pub count: usize,
}

/// One skill name served by more than one source.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SkillClashDoctor {
    /// The skill name.
    pub name: String,
    /// `builtin` first, then the domains in config order.
    pub sources: Vec<String>,
}

/// One domain's provisioning diagnostics, straight off
/// [`provision::status`]: its decision, how many artifacts of each kind it
/// ships and, for a team domain with at least one out-of-subtree
/// `Provisioning` declaration, whether its artifact mirror has been pulled
/// down from the origin yet. Only domains that declare a `Provisioning`
/// section at all appear here - a domain with nothing to ship has nothing to
/// report.
#[derive(Debug, Clone, Serialize)]
pub struct ProvisioningDomainDoctor {
    /// The domain name.
    pub name: String,
    /// `"allowed"`, `"only"`, `"denied"`, `"default"` (nobody decided here and
    /// the domain's MANIFEST allows what it ships) or `"undecided"`.
    pub decision: String,
    /// [`crystalline_core::manifest::ArtifactType::id`] to how many
    /// artifacts of that kind the domain ships.
    pub counts: BTreeMap<String, usize>,
    /// Whether the artifact mirror is present at this team domain's origin
    /// state directory. `None` unless this is a team domain with at least
    /// one out-of-subtree declaration (a `../`-climbing path) - the only
    /// case a mirror is ever expected. The mirror itself is populated by the
    /// same poller that keeps the domain's engrams current, never by doctor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mirror_present: Option<bool>,
    /// The lists of the decision when it is a pick (`except` and `also`, or
    /// `only`). Absent for `true`, `false` and undecided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<crystalline_core::config::Provision>,
    /// Names in the decision the domain does not ship now. A warning, never
    /// a counted problem, and `--fix` leaves the decision alone.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stale: Vec<String>,
    /// Names in the decision that are not `<kind>/<name>`. A warning too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub malformed: Vec<String>,
}

/// What the Claude Desktop record says is wrong, if anything. Built from
/// `<state_dir>/claude-desktop.json` alone: doctor never asks Claude Desktop
/// anything and never opens anything. Every flag is a warning, never a
/// counted problem, and `--fix` leaves it alone (a fix would open a dialog).
#[derive(Debug, Clone, Default, Serialize)]
pub struct ClaudeDesktopDoctor {
    /// The record file.
    pub record_path: String,
    /// Why the record could not be read; the other fields are then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_error: Option<String>,
    /// The extension the last install built.
    pub extension: Option<crystalline_core::desktop_record::ExtensionRecord>,
    /// The extension's version is below the oldest launcher this Crystalline
    /// works with.
    pub launcher_outdated: bool,
    /// The pinned binary is not an executable file any more.
    pub binary_missing: bool,
    /// The pinned binary sits in a versioned Homebrew folder (`Cellar`),
    /// which an upgrade removes.
    pub binary_in_cellar: bool,
    /// The version the pinned binary reports, when it was asked and answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_version: Option<String>,
    /// The pinned binary reports a version older than this Crystalline.
    pub binary_older: bool,
    /// The launcher the extension carries differs from this Crystalline's.
    pub launcher_changed: bool,
    /// The extension was built for an older Crystalline than this one and
    /// no update was offered to Claude Desktop yet.
    pub update_pending: bool,
    /// `"missing"` or `"incomplete"` when the built bundle is not usable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    /// The skill zip saved last.
    pub skill: Option<crystalline_core::desktop_record::SkillRecord>,
    /// This Crystalline ships a different skill text than the one saved.
    pub skill_changed: bool,
}

const DESKTOP_FIX: &str = "Run: crystalline install claude-desktop";

/// Judge a record. Pure: `is_executable` says whether a path is an
/// executable file, so tests need no files. The checks that need the disk
/// (the bundle, the binary's version) are filled in by
/// [`check_claude_desktop`].
fn assess_desktop(
    record: &crystalline_core::desktop_record::DesktopRecord,
    is_executable: impl Fn(&Path) -> bool,
) -> ClaudeDesktopDoctor {
    let own = env!("CARGO_PKG_VERSION");
    let mut doctor = ClaudeDesktopDoctor {
        extension: record.extension.clone(),
        skill: record.skill.clone(),
        ..ClaudeDesktopDoctor::default()
    };
    if let Some(ext) = &record.extension {
        let parses = crystalline_core::version::version_at_least(&ext.version, "0.0.0");
        let (a, b, c) = crystalline_service::client::MINIMUM_LAUNCHER;
        doctor.launcher_outdated = parses
            && !crystalline_core::version::version_at_least(&ext.version, &format!("{a}.{b}.{c}"));
        let binary = Path::new(&ext.binary);
        doctor.binary_missing = !is_executable(binary);
        doctor.binary_in_cellar = !doctor.binary_missing
            && binary
                .components()
                .any(|c| c.as_os_str() == std::ffi::OsStr::new("Cellar"));
        doctor.launcher_changed =
            ext.shim_sha256 != crystalline_core::desktop_extension::shim_sha256();
        doctor.update_pending = parses
            && !crystalline_core::version::version_at_least(&ext.version, own)
            && record.offered.as_deref() != Some(own);
    }
    if let Some(skill) = &record.skill {
        doctor.skill_changed = crystalline_core::skill(&skill.name).is_some_and(|asset| {
            crystalline_core::desktop_extension::sha256_hex(asset.content.as_bytes())
                != skill.sha256
        });
    }
    doctor
}

/// How long doctor waits for a running daemon's skill engram listing before
/// it counts every skill engram copy as current.
const SERVED_SKILLS_WAIT: std::time::Duration = std::time::Duration::from_millis(2000);

/// Ask a binary for its version, giving up after `limit`. `None` when it
/// does not answer in the form `<name> <version>`.
fn binary_version(binary: &Path, limit: std::time::Duration) -> Option<String> {
    let line = version_line(binary, limit)?;
    let version = line.split_whitespace().last()?;
    crystalline_core::version::version_at_least(version, "0.0.0").then(|| version.to_string())
}

/// Read the Claude Desktop record and judge it. `None` when there is no
/// record: the person never installed the extension.
fn check_claude_desktop() -> Option<ClaudeDesktopDoctor> {
    let path = crystalline_core::desktop_record::record_path().ok()?;
    check_claude_desktop_at(&path, VERSION_PROBE_LIMIT)
}

/// [`check_claude_desktop`] for the record at `path`, with the version
/// probe limited to `limit`.
fn check_claude_desktop_at(path: &Path, limit: std::time::Duration) -> Option<ClaudeDesktopDoctor> {
    match crystalline_core::desktop_record::load(path) {
        Ok(None) => None,
        Err(reason) => Some(ClaudeDesktopDoctor {
            record_path: path.display().to_string(),
            record_error: Some(reason.to_string()),
            ..ClaudeDesktopDoctor::default()
        }),
        Ok(Some(record)) => {
            let mut doctor = assess_desktop(&record, crystalline_core::program::is_executable);
            doctor.record_path = path.display().to_string();
            if let Some(ext) = &record.extension {
                if !doctor.binary_missing {
                    doctor.binary_version = binary_version(Path::new(&ext.binary), limit);
                    doctor.binary_older = doctor.binary_version.as_deref().is_some_and(|v| {
                        !crystalline_core::version::version_at_least(v, env!("CARGO_PKG_VERSION"))
                    });
                }
                doctor.bundle = match std::fs::read(&ext.file) {
                    Err(_) => Some("missing".to_string()),
                    Ok(bytes) if crystalline_core::desktop_extension::is_complete(&bytes) => None,
                    Ok(_) => Some("incomplete".to_string()),
                };
            }
            Some(doctor)
        }
    }
}

/// The ownership and durable state block of a Postgres database.
fn render_durable_state(out: &mut String, block: &serde_json::Value) {
    use std::fmt::Write as _;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or("unknown").to_string();
    let _ = writeln!(out, "ownership and durable state:");
    let _ = writeln!(out, "  database: postgres {}", text(&block["database"]));
    let _ = writeln!(out, "  role: {}", text(&block["role"]));
    let owner = &block["owner"];
    let line = match block["owner_state"].as_str() {
        Some("owned") => format!(
            "{} (pid {}, version {}, since {})",
            text(&owner["label"]),
            owner["pid"].as_i64().unwrap_or(0),
            text(&owner["version"]),
            text(&owner["since"]),
        ),
        Some("free") => "none, no instance owns the database".to_string(),
        Some("unknown") => format!(
            "could not read who owns the database ({})",
            block["owner_error"].as_str().unwrap_or("unknown")
        ),
        _ => "an instance that has not announced itself yet".to_string(),
    };
    let _ = writeln!(out, "  owner: {line}");
    let _ = writeln!(out, "  accounts: in {}", text(&block["accounts"]));
    let config = &block["config"];
    let document = match config["document"].as_str() {
        Some("saved") => format!("saved, updated {}", text(&config["document_updated"])),
        Some("none") => "not saved yet".to_string(),
        _ => format!(
            "not read ({})",
            config["document_error"].as_str().unwrap_or("unknown")
        ),
    };
    let base = match config["base_path"].as_str() {
        Some(path) => format!("config.yaml {path} read as base"),
        None => "no config.yaml".to_string(),
    };
    let _ = writeln!(out, "  configuration: document {document}; {base}");
    let base_domains: Vec<&str> = config["base_domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str())
        .collect();
    if !base_domains.is_empty() {
        let _ = writeln!(
            out,
            "  config.yaml registers {}: they cannot be removed, purged or renamed while the configuration lives in the database",
            base_domains.join(", ")
        );
    }
    let secrets = &block["secrets"];
    let sealed = match secrets["sealed"].as_u64() {
        Some(n) => format!("{n} sealed in the database"),
        None => format!(
            "not counted ({})",
            secrets["error"].as_str().unwrap_or("unknown")
        ),
    };
    let key = if secrets["key_configured"].as_bool() == Some(true) {
        "a key is configured"
    } else {
        "no key is configured here, so a GitHub token changes only on the active instance"
    };
    let _ = writeln!(out, "  secrets: {sealed}; {key}");
    let app_error = block["github_app"]["error"].as_str().unwrap_or("unknown");
    let app = match block["github_app"]["source"].as_str() {
        Some("env") => "from the environment".to_string(),
        Some("env_error") => format!("from the environment, but it cannot be used ({app_error})"),
        Some("vault") => "sealed in the database".to_string(),
        Some("none") => "none".to_string(),
        Some("unread") => format!("not read ({app_error})"),
        _ => "not checked (a saved App would be sealed in the database)".to_string(),
    };
    let _ = writeln!(out, "  github app: {app}");
    for warning in block["warnings"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "  [warning] {}", text(warning));
    }
}

/// The `claude desktop` section.
fn render_claude_desktop(out: &mut String, d: &ClaudeDesktopDoctor) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "claude desktop ({}):", d.record_path);
    if let Some(reason) = &d.record_error {
        let _ = writeln!(
            out,
            "  [warning] the record could not be read: {reason}. {DESKTOP_FIX}"
        );
    }
    if let Some(ext) = &d.extension {
        let _ = writeln!(
            out,
            "  extension built {} for Crystalline {}, runs {}",
            ext.built_at, ext.version, ext.binary
        );
        if d.launcher_outdated {
            let _ = writeln!(
                out,
                "  [warning] the extension is older than this Crystalline supports. {DESKTOP_FIX}"
            );
        }
        if d.binary_missing {
            let _ = writeln!(
                out,
                "  [warning] {} is gone, so the extension falls back to its own search. {DESKTOP_FIX}",
                ext.binary
            );
        }
        if d.binary_in_cellar {
            let _ = writeln!(
                out,
                "  [warning] {} sits in a versioned Homebrew folder that an upgrade removes. Put a stable crystalline first on PATH, for example /opt/homebrew/bin. Then run: crystalline install claude-desktop",
                ext.binary
            );
        }
        if d.binary_older {
            let _ = writeln!(
                out,
                "  [warning] {} runs Crystalline {}, which is older than this one. {DESKTOP_FIX}",
                ext.binary,
                d.binary_version.as_deref().unwrap_or("?")
            );
        }
        if d.launcher_changed {
            let _ = writeln!(
                out,
                "  [warning] this Crystalline has a newer extension launcher. {DESKTOP_FIX}"
            );
        }
        if d.update_pending {
            let _ = writeln!(
                out,
                "  [warning] the extension is for Crystalline {}, and no update was offered to Claude Desktop yet. It is offered when Claude Desktop next starts the extension. Or run: crystalline install claude-desktop",
                ext.version
            );
        }
        match d.bundle.as_deref() {
            Some("missing") => {
                let _ = writeln!(
                    out,
                    "  [warning] the extension file {} is gone. {DESKTOP_FIX}",
                    ext.file
                );
            }
            Some(_) => {
                let _ = writeln!(
                    out,
                    "  [warning] the extension file {} is not a complete extension. {DESKTOP_FIX}",
                    ext.file
                );
            }
            None => {}
        }
    }
    if let Some(skill) = &d.skill {
        let _ = writeln!(out, "  skill saved {}: {}", skill.saved_at, skill.file);
        if d.skill_changed {
            let _ = writeln!(
                out,
                "  [warning] the crystalline-intelligence skill changed since you saved it. {DESKTOP_FIX}"
            );
        }
    }
    let _ = writeln!(
        out,
        "  Crystalline cannot see what Claude Desktop has installed. These lines show what Crystalline did last."
    );
}

/// One installed harness's provisioning diagnostics: installed counts read
/// straight from the receipt, drift and orphaned counts compared against
/// the harness's current desired set, and locally edited and missing counts
/// compared against the installed files themselves. Gated to installed
/// harnesses only, the same [`provision::installed_harnesses`] gate `apply`
/// and `status` use - a harness that was never onboarded has nothing to
/// compare against.
#[derive(Debug, Clone, Serialize)]
pub struct ProvisioningHarnessDoctor {
    /// The harness's stable identifier.
    pub harness: String,
    /// How many files the receipt records as installed for this harness.
    pub installed_files: usize,
    /// How many MCP servers the receipt records as installed for this
    /// harness.
    pub installed_mcps: usize,
    /// How many recorded rows (files and mcps together) have drifted: their
    /// domain now ships different bytes than the receipt last recorded, so
    /// the next reconcile would update them. Counted only, never
    /// reconciled here.
    pub drift: usize,
    /// How many installed files differ locally from the receipt's hash - a
    /// user's own edit since the last reconcile, left alone by design.
    pub edited: usize,
    /// How many recorded rows (files and mcps together) are orphaned:
    /// recorded but no longer part of what any opted-in domain would ship,
    /// whether that domain opted out, was removed from the config entirely
    /// or its manifest stopped declaring the artifact. The next reconcile
    /// retires them.
    pub orphaned: usize,
    /// How many installed files the receipt records but that are no longer
    /// on disk at the harness - deleted by hand since the last reconcile,
    /// which reinstalls them.
    pub missing: usize,
    /// The harness that owns the skills folder this one shares or reads;
    /// every count above is zero then, since the owner's row carries them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covered_by: Option<String>,
    /// Whether this harness reads skills over MCP; its counts then leave
    /// skills out.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skills_over_mcp: bool,
}

/// One domain still awaiting a provisioning decision, named with the counts
/// it would ship.
#[derive(Debug, Clone, Serialize)]
pub struct ProvisioningPendingDoctor {
    /// The domain name.
    pub domain: String,
    /// [`crystalline_core::manifest::ArtifactType::id`] to how many
    /// artifacts of that kind the domain would ship.
    pub counts: BTreeMap<String, usize>,
}

/// Provisioning diagnostics: every declaring domain's decision and shipped
/// counts, every installed harness's drift/edited/orphaned/missing counts
/// against the provisioning receipt, and every domain still awaiting a
/// decision. Read-only throughout, straight off [`provision::status`]:
/// never writes the receipt, never touches a harness's own config directory
/// and never spawns a harness CLI.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProvisioningDoctor {
    /// Every domain that declares a `Provisioning` section.
    pub domains: Vec<ProvisioningDomainDoctor>,
    /// Every installed harness's diagnostics.
    pub harnesses: Vec<ProvisioningHarnessDoctor>,
    /// Domains still awaiting a decision.
    pub pending: Vec<ProvisioningPendingDoctor>,
    /// Skills an uninstalled harness left in a folder an installed harness
    /// still reads. Each is a problem until the next reconcile retires it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stranded: Vec<ProvisioningStrandedDoctor>,
}

/// Provisioned skills an uninstalled harness left behind in a folder that no
/// installed harness writes and an installed one still reads, so they keep
/// loading there even after a `deny`. The next `crystalline provision` (or
/// session start) retires them.
#[derive(Debug, Clone, Serialize)]
pub struct ProvisioningStrandedDoctor {
    /// The uninstalled harness whose receipt row still records the files.
    pub harness: String,
    /// The installed harness that still reads the folder.
    pub read_by: String,
    /// The folder the files sit in.
    pub folder: String,
    /// How many skills files are recorded there.
    pub files: usize,
}

/// One domain the index still holds rows for and nobody registers any more:
/// what a 0.17.0 removal left behind, and what any row that outlives its
/// registration becomes.
///
/// Its rows are already unanswerable - search, counts and facets all skip a
/// domain this instance has no registration for - so this section is about
/// reclaiming the disk they sit on, never about what an answer contains.
#[derive(Debug, Clone, Serialize)]
pub struct OrphanedDomainDoctor {
    /// The domain name the index knows the rows under.
    pub name: String,
    /// The domain kind, `file` or `virtual`.
    pub kind: String,
    /// How many engram rows are at stake.
    pub engrams: i64,
    /// How long this domain has been absent from the configuration, in whole
    /// days. `None` when the index has never recorded it as registered, which
    /// is every row inherited from a version that did not stamp them: no age
    /// rather than an age of nothing.
    pub age_days: Option<i64>,
    /// Whether `--fix` would collect these rows, and did when this run
    /// carried it. False for the rows nothing collects: a virtual domain's,
    /// and every domain's on a read-only instance.
    pub collectable: bool,
    /// Whether this run actually collected them.
    pub collected: bool,
    /// Why a row that was kept was kept, in the engine's own word:
    /// `virtual`, `no_rows`, `grace`, `unstamped`, `read_only` or
    /// `hosted_elsewhere`. `None` when it was collected or would be. Only
    /// `virtual`, `read_only` and `hosted_elsewhere` can reach a `doctor`
    /// run, which asks on the on-demand path and consults no stamp, but the
    /// word is carried verbatim rather than narrowed: the render reads it
    /// through [`KeptReason`], whose vocabulary is the whole of the engine's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
    /// Whether this run dropped the domain's empty row itself, so its name is
    /// free for a rename or an adoption. Only `--fix` drops one: the row of a
    /// domain it just collected, or one an older version's `domain remove`
    /// left behind with nothing in it.
    pub row_dropped: bool,
    /// Whether a `--fix` run would drop the empty row. An empty row left
    /// behind is a problem until it is dropped: it holds the name against a
    /// rename or an adoption onto it.
    pub row_droppable: bool,
}

/// Rows whose domain nobody registers any more, and, when the whole check
/// declined, why.
///
/// `None` on [`DoctorReport::orphaned_rows`] when the check did not run at
/// all: a `--domain` run (an unregistered domain can never be the one named),
/// a machine with no index yet, or no route to the one it has.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OrphanedRowsDoctor {
    /// One entry per domain the index holds rows for and the configuration
    /// does not name. A domain whose rows are already gone is not listed:
    /// there is nothing at stake and nothing to do.
    pub domains: Vec<OrphanedDomainDoctor>,
    /// Why nothing was collected, when nothing could be: a read-only
    /// instance, or a configuration that could not be read (and a domain
    /// cannot be shown absent from a file nobody can read).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// What went wrong when the check could not be made at all: the daemon
    /// refused the request, or the index failed under it. Reported rather
    /// than swallowed, because an empty section and a section that could not
    /// be filled look identical to a reader and mean opposite things.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The engine's word for why a kept row was kept, as a closed set.
///
/// The render matches this exhaustively, so a word added here without a line
/// to print for it does not compile. A word the engine grows and this build
/// does not know parses as `None` and gets a sentence that stays true whatever
/// it turns out to mean - the one thing a render must never do is assert
/// something about a reason it cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeptReason {
    /// A virtual domain's rows are its only copy.
    Virtual,
    /// Nothing left to collect.
    NoRows,
    /// Absent from the configuration, but not for long enough yet.
    Grace,
    /// Absent, and never recorded as registered, so its clock starts now.
    Unstamped,
    /// This instance is read-only.
    ReadOnly,
    /// Another instance holds this domain's host lock and is still serving it.
    HostedElsewhere,
}

impl KeptReason {
    /// The engine's word, or `None` for one this build does not know.
    fn from_word(word: &str) -> Option<KeptReason> {
        match word {
            "virtual" => Some(KeptReason::Virtual),
            "no_rows" => Some(KeptReason::NoRows),
            "grace" => Some(KeptReason::Grace),
            "unstamped" => Some(KeptReason::Unstamped),
            "read_only" => Some(KeptReason::ReadOnly),
            "hosted_elsewhere" => Some(KeptReason::HostedElsewhere),
            _ => None,
        }
    }
}

/// Advisory tag-hygiene diagnostics: near-duplicate tag clusters across the
/// whole index. Purely informational, the same stance provisioning takes:
/// never feeds [`DoctorReport::remaining_problems`], since consolidating tags is
/// a judgment call for a person, not a fault to fail on.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TagsDoctor {
    /// Near-duplicate tag clusters to consider merging.
    pub clusters: Vec<TagCluster>,
}

/// A domain whose declared name is another domain's local name here.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShadowedNameDoctor {
    /// The shadowed domain's local name.
    pub domain: String,
    /// The name its MANIFEST declares.
    pub canonical: String,
    /// The domain that answers to that name here.
    #[serde(default)]
    pub held_by: Option<String>,
}

/// A declared name more than one domain claims, none registered under it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NameConflictDoctor {
    /// The contested name.
    pub name: String,
    /// The local names of the domains that declare it, sorted.
    pub claimants: Vec<String>,
}

/// A machine-local alias that does not resolve because its spelling is taken.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DroppedAliasDoctor {
    /// The domain that lists the alias.
    pub domain: String,
    /// The alias.
    pub alias: String,
    /// The domain that owns the spelling, `None` when no single one does.
    #[serde(default)]
    pub held_by: Option<String>,
}

/// A team domain whose MANIFEST declares no `domain_name`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TeamNameDoctor {
    /// The local name this machine uses.
    pub domain: String,
    /// The repository it comes from.
    pub repo: String,
}

/// A derived domain whose declared name it has not taken on yet.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdoptionPendingDoctor {
    /// The local name it still has.
    pub domain: String,
    /// The name its MANIFEST declares.
    pub canonical: String,
    /// The declared name the last adoption recorded, if any.
    #[serde(default)]
    pub canonical_seen: Option<String>,
    /// Why the rename has not happened, when that is known.
    #[serde(default)]
    pub reason: Option<String>,
}

/// One engram's links that spell a domain by a name only this machine uses.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalSpellingDoctor {
    /// The domain the engram lives in.
    pub domain: String,
    /// The engram's domain-relative path.
    pub path: String,
    /// The spelling it uses: a local name or an alias.
    pub spelling: String,
    /// The domain's declared name, which `--fix` writes instead.
    pub canonical: String,
    /// How many links and URLs spell it that way.
    pub count: u64,
    /// Whether the fix already sits in the owner's draft of a domain that
    /// reviews changes: written, and waiting for review rather than for
    /// `--fix`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_draft: bool,
}

/// A rename a MANIFEST made that nobody has finished or kept yet.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RenamePendingDoctor {
    /// The domain's local name, which it keeps.
    pub domain: String,
    /// The name its MANIFEST declared before.
    pub from: String,
    /// The name its MANIFEST declares now.
    pub to: String,
    /// When a sync saw the change, as RFC 3339 text.
    pub seen_at: String,
}

/// The domain name findings. Shadowed and contested names, dropped aliases,
/// team domains without a declared name and adoptions still waiting are
/// warnings and hints: they never feed [`DoctorReport::remaining_problems`].
/// Links spelled with a name only this machine uses, and renames a MANIFEST
/// made that nobody answered, are problems until `--fix` respells them.
///
/// `None` on [`DoctorReport::names`] when the check did not run: a `--domain`
/// run, or no route to the index.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NamesDoctor {
    #[serde(default)]
    pub shadowed: Vec<ShadowedNameDoctor>,
    #[serde(default)]
    pub conflicts: Vec<NameConflictDoctor>,
    #[serde(default)]
    pub dropped_aliases: Vec<DroppedAliasDoctor>,
    #[serde(default)]
    pub team_without_domain_name: Vec<TeamNameDoctor>,
    #[serde(default)]
    pub adoption_pending: Vec<AdoptionPendingDoctor>,
    #[serde(default)]
    pub local_spellings: Vec<LocalSpellingDoctor>,
    #[serde(default)]
    pub rename_pending: Vec<RenamePendingDoctor>,
    /// The domains whose MANIFEST rename `--fix` finished.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub renames_finished: Vec<String>,
    /// Why `--fix` could not finish a MANIFEST rename, one `domain: reason`
    /// each, or the one reason it could finish none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rename_fix_errors: Vec<String>,
    /// How many links `--fix` respelled, present only on a `--fix` run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<u64>,
    /// Why `--fix` could not respell them (a read-only instance), when it
    /// could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_error: Option<String>,
    /// What went wrong when the check could not be made at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What Task Scheduler holds for this user: the task that starts the daemon
/// at sign-in, outside any app package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "name", rename_all = "snake_case")]
pub enum TaskFinding {
    Missing,
    ForOthers(String),
    Ready(String),
    /// Task Scheduler refused the query for this task name.
    Refused(String),
}

/// The text of every `<tag>` element in `xml`, trimmed. Tag names compare
/// without case.
fn element_texts<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let lower = xml.to_ascii_lowercase();
    let open = format!("<{}>", tag.to_ascii_lowercase());
    let close = format!("</{}>", tag.to_ascii_lowercase());
    let mut texts = Vec::new();
    let mut from = 0;
    while let Some(start) = lower[from..].find(&open).map(|i| from + i + open.len()) {
        let Some(end) = lower[start..].find(&close).map(|i| start + i) else {
            break;
        };
        texts.push(xml[start..end].trim());
        from = end + close.len();
    }
    texts
}

/// The `<Principals>` block of a task definition, or the whole text when it
/// has none. A per-user task names its account in the logon trigger too,
/// and only the principal says who the task runs for.
fn principals_block(xml: &str) -> &str {
    let lower = xml.to_ascii_lowercase();
    match (lower.find("<principals>"), lower.find("</principals>")) {
        (Some(start), Some(end)) if start < end => &xml[start..end],
        _ => xml,
    }
}

/// `DOMAIN\name` split into its domain (if any) and its name.
fn account_parts(account: &str) -> (Option<&str>, &str) {
    match account.rsplit_once('\\') {
        Some((domain, name)) => (Some(domain), name),
        None => (None, account),
    }
}

/// Whether two account names are the same account: compared without case,
/// as Windows compares them, and the name alone when one side carries no
/// domain.
fn same_account(a: &str, b: &str) -> bool {
    let (a_domain, a_name) = account_parts(a);
    let (b_domain, b_name) = account_parts(b);
    let names_match = a_name.to_lowercase() == b_name.to_lowercase();
    match (a_domain, b_domain) {
        (Some(x), Some(y)) => names_match && x.to_lowercase() == y.to_lowercase(),
        _ => names_match,
    }
}

/// A task runs for this user when its principal is a group (only the MSI
/// registers one, for the Users group) or this account, and is taken to
/// when its principal cannot be read at all. A principal that is this
/// account's SID is this account too. The task under this user's own name
/// with their SID (`\Crystalline Daemon for <name> (<SID>)`) is taken as
/// theirs, as the bridge takes it: Task Scheduler may print the account as
/// a SID, and a name outside ASCII may not survive the decoding of its
/// output. The 0.24.0 name without the SID is judged by its principal like
/// any other.
pub(crate) fn task_finding(
    name: Option<&str>,
    xml: Option<&str>,
    account: &str,
    sid: Option<&str>,
) -> TaskFinding {
    let Some(name) = name else {
        return TaskFinding::Missing;
    };
    let own_name = !account.is_empty()
        && sid.is_some_and(|sid| {
            name.eq_ignore_ascii_case(&crystalline_service::daemon_task::user_task_name(
                account_parts(account).1,
                sid,
            ))
        });
    if own_name {
        return TaskFinding::Ready(name.to_string());
    }
    // No definition, or one with no principal doctor can read: doctor
    // cannot tell, so it says nothing, as it does for the command.
    let Some(xml) = xml else {
        return TaskFinding::Ready(name.to_string());
    };
    let principals = principals_block(xml);
    let groups = element_texts(principals, "GroupId");
    let users = element_texts(principals, "UserId");
    let unreadable = groups.is_empty() && users.is_empty();
    let for_me = (!account.is_empty() && users.iter().any(|user| same_account(user, account)))
        || sid.is_some_and(|sid| users.iter().any(|user| user.eq_ignore_ascii_case(sid)));
    if unreadable || !groups.is_empty() || for_me {
        TaskFinding::Ready(name.to_string())
    } else {
        TaskFinding::ForOthers(name.to_string())
    }
}

/// The program a task definition starts: the text of its `<Command>`,
/// without the quotes around it and with the XML escapes undone. `None`
/// when the definition names none.
pub(crate) fn task_command(xml: &str) -> Option<std::path::PathBuf> {
    let text = element_texts(xml, "Command").into_iter().next()?;
    let text = text
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    let path = text.trim().trim_matches('"').trim();
    (!path.is_empty()).then(|| std::path::PathBuf::from(path))
}

/// The daemon task as doctor found it and what `--fix` did about it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TaskDoctor {
    pub finding: Option<TaskFinding>,
    /// The program a task that runs for this user starts, when that file is
    /// gone (the task survived an uninstall, or the binary moved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone_command: Option<String>,
    /// The task `--fix` registered for this user.
    pub registered_now: Option<String>,
    /// Why `--fix` could not register it.
    pub error: Option<String>,
    /// This user's task under the name 0.24.0 gave it, without the SID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_name: Option<String>,
    /// The 0.24.0-named task `--fix` removed, after it registered the new
    /// one or because the machine task is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_old: Option<String>,
    /// Why Task Scheduler would not remove the 0.24.0-named task: a fix that
    /// did not finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_refused: Option<String>,
    /// Windows' words when Task Scheduler refused the query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

impl TaskDoctor {
    /// Whether the task still keeps Claude Desktop from starting the daemon.
    fn is_problem(&self) -> bool {
        let ready =
            matches!(self.finding, Some(TaskFinding::Ready(_))) && self.gone_command.is_none();
        (!ready && self.registered_now.is_none()) || self.old_refused.is_some()
    }
}

/// What `--fix` may do about the task doctor found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskRepair {
    /// The task runs for this user and starts a binary that is there.
    Nothing,
    /// Register this user's own task (again, with `/F`).
    Register,
    /// Only an administrator can help: the machine task is found first by
    /// every bridge, so a per-user task beside it would never run.
    Administrator,
}

/// What `--fix` does, from the task doctor found, its repair and this
/// user's 0.24.0-named task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskFix {
    Nothing,
    /// Register this user's task under the name with the SID, then remove
    /// the 0.24.0-named one if there is one.
    Register,
    /// Only remove the 0.24.0-named task: the machine task, which every
    /// bridge finds first, or this user's own task with the SID is ready.
    RemoveOld,
}

/// What `--fix` does about `task` with `repair`. An old-named task beside a
/// ready machine task, or beside this user's own ready task under the name
/// with the SID, is redundant, so it is removed and nothing is registered;
/// when the old-named task is itself the ready one it is moved to the new
/// name.
/// A refused query is repaired as a missing task: register this user's
/// own, which also moves an old-named one.
pub(crate) fn task_fix(task: &TaskDoctor, repair: TaskRepair) -> TaskFix {
    match repair {
        _ if matches!(task.finding, Some(TaskFinding::Refused(_))) => TaskFix::Register,
        TaskRepair::Register => TaskFix::Register,
        TaskRepair::Administrator => TaskFix::Nothing,
        TaskRepair::Nothing if task.old_name.is_none() => TaskFix::Nothing,
        TaskRepair::Nothing => match &task.finding {
            Some(TaskFinding::Ready(name)) if is_machine_task(name) => TaskFix::RemoveOld,
            // This user's own task under the name with the SID is ready, so
            // the 0.24.0-named one is a leftover (Task Scheduler refused its
            // delete before): removing it needs no MSI binary.
            Some(TaskFinding::Ready(name))
                if task
                    .old_name
                    .as_deref()
                    .is_some_and(|old| !old.eq_ignore_ascii_case(name)) =>
            {
                TaskFix::RemoveOld
            }
            _ => TaskFix::Register,
        },
    }
}

/// The report for a task query Task Scheduler refused, and what `--fix`
/// may do about it: what it does for a missing task. The not-found words
/// are in the system's default language and `schtasks` speaks the user's
/// display language, so where the two differ a missing task reads as
/// refused.
pub(crate) fn refused_task(
    refused: crystalline_service::daemon_task::Refused,
) -> (TaskDoctor, TaskRepair) {
    (
        TaskDoctor {
            finding: Some(TaskFinding::Refused(refused.task)),
            refused: Some(refused.detail),
            ..TaskDoctor::default()
        },
        TaskRepair::Register,
    )
}

fn is_machine_task(name: &str) -> bool {
    name.eq_ignore_ascii_case(crystalline_service::daemon_task::MACHINE_TASK_NAME)
}

/// The task found under `name` (with its definition `xml`, when it could be
/// read) for `account`, and what `--fix` may do about it. `exists` says
/// whether the program the task starts is there. Arguments and trigger are
/// not checked, and a definition that names no program is taken as fine.
pub(crate) fn assess_task(
    name: Option<&str>,
    xml: Option<&str>,
    account: &str,
    sid: Option<&str>,
    exists: impl Fn(&Path) -> bool,
) -> (TaskDoctor, TaskRepair) {
    let finding = task_finding(name, xml, account, sid);
    let gone_command = match finding {
        TaskFinding::Ready(_) => xml
            .and_then(task_command)
            .filter(|command| !exists(command))
            .map(|command| command.display().to_string()),
        _ => None,
    };
    let repair = match (&finding, &gone_command) {
        (TaskFinding::Missing, _) => TaskRepair::Register,
        (TaskFinding::Ready(_), None) => TaskRepair::Nothing,
        (TaskFinding::Ready(name) | TaskFinding::ForOthers(name), _) if is_machine_task(name) => {
            TaskRepair::Administrator
        }
        _ => TaskRepair::Register,
    };
    let task = TaskDoctor {
        finding: Some(finding),
        gone_command,
        ..TaskDoctor::default()
    };
    (task, repair)
}

/// Whether the task concerns this machine at all: the binary is the one the
/// MSI installed (under `Program Files\Crystalline\bin`), or Claude Desktop
/// is installed (a `Packages\Claude_*` folder under `LOCALAPPDATA`). A
/// Windows user who took the zip or `cargo install` and has no Claude Desktop
/// needs no task, and a test binary under `target\` must never register one.
pub(crate) fn task_concerns_this_machine(
    exe: &Path,
    program_files: &[std::path::PathBuf],
    claude_desktop_installed: bool,
) -> bool {
    let installed = program_files
        .iter()
        .any(|root| exe.starts_with(root.join("Crystalline").join("bin")));
    installed || claude_desktop_installed
}

fn claude_desktop_installed() -> bool {
    std::env::var_os("LOCALAPPDATA")
        .map(|local| std::path::PathBuf::from(local).join("Packages"))
        .and_then(|packages| std::fs::read_dir(packages).ok())
        .is_some_and(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().starts_with("Claude_"))
        })
}

/// Why `--fix` registers no task for this binary: it registers only for the
/// binary in the MSI's default folder.
const NOT_THE_MSI_BINARY: &str = r"this crystalline is not in Program Files\Crystalline\bin, so --fix registers no task for it. Install the MSI";

/// Windows only: the task, and with `fix` a task for this user when none
/// runs for them or theirs starts a binary that is gone. `--fix` registers
/// only for the binary the MSI installed, so the task never points at a
/// copy that may move or go, and never beside a machine task, which every
/// bridge finds first. This user's task under the 0.24.0 name is removed
/// when the machine task is ready, and otherwise moved to the name with the
/// SID ([`task_fix`]).
fn check_task(fix: bool) -> Option<TaskDoctor> {
    use crystalline_service::daemon_task;
    if !cfg!(windows) {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let program_files: Vec<std::path::PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(std::env::var_os)
        .map(std::path::PathBuf::from)
        .collect();
    if !task_concerns_this_machine(&exe, &program_files, claude_desktop_installed()) {
        return None;
    }
    let installed = task_concerns_this_machine(&exe, &program_files, false);
    // The runner every bridge uses, so a debug build's test seam
    // (`CRYSTALLINE_TEST_DAEMON_TASK`) stands in for Task Scheduler here too.
    let tasks = daemon_task::for_this_process();
    let me = daemon_task::ThisUser::here();
    let found = tasks.find();
    let name = found.clone().ok().flatten();
    let xml = name.as_deref().and_then(|name| tasks.definition(name));
    let (mut report, repair) = match found {
        Err(refused) => refused_task(refused),
        Ok(_) => assess_task(
            name.as_deref(),
            xml.as_deref(),
            &me.account,
            me.sid.as_deref(),
            Path::is_file,
        ),
    };
    report.old_name = tasks.legacy();
    if !fix {
        return Some(report);
    }
    let what = task_fix(&report, repair);
    apply_task_fix(
        &mut report,
        what,
        installed,
        // The real schtasks, past the DaemonTask seam: no seam stands for a delete.
        daemon_task::remove_legacy_for_this_user,
        || daemon_task::register_for_this_user(&exe),
    );
    Some(report)
}

/// Carry out `fix` on `report`: `remove_old` only removes this user's
/// 0.24.0-named task, `register` registers this user's own and then moves
/// the old one. `installed` is whether this binary is the one the MSI
/// installed; `--fix` registers only for that one. Split from
/// [`check_task`], which runs only on Windows, so the wiring is tested on
/// every platform.
pub(crate) fn apply_task_fix(
    report: &mut TaskDoctor,
    fix: TaskFix,
    installed: bool,
    remove_old: impl FnOnce() -> crystalline_service::daemon_task::Moved,
    register: impl FnOnce() -> Result<(String, crystalline_service::daemon_task::Moved), String>,
) {
    use crystalline_service::daemon_task::Moved;
    let moved = match fix {
        TaskFix::Nothing => Moved::Nothing,
        TaskFix::RemoveOld => remove_old(),
        TaskFix::Register if !installed => {
            report.error = Some(NOT_THE_MSI_BINARY.to_string());
            Moved::Nothing
        }
        // The new name is registered first, the old one removed after.
        TaskFix::Register => match register() {
            Ok((name, moved)) => {
                report.registered_now = Some(name);
                moved
            }
            Err(e) => {
                report.error = Some(e);
                Moved::Nothing
            }
        },
    };
    match moved {
        Moved::Nothing => {}
        Moved::Removed(old) => report.moved_old = Some(old),
        Moved::Refused { task, why } => {
            report.old_name = Some(task);
            report.old_refused = Some(why);
        }
    }
}

/// Lock folders hf-hub left in the model cache for a model that is not cached
/// any more (see [`crystalline_index::stale_model_lock_dirs`]). Never a
/// problem: `remaining_problems` does not count it, as for stale weights.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ModelLocksDoctor {
    /// The repository ids whose lock folder is left behind, sorted.
    pub stale: Vec<String>,
    /// The ones `--fix` removed.
    pub removed: Vec<String>,
}

/// The full `doctor` report.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DoctorReport {
    /// Why the configuration could not be loaded, such as a misspelled key.
    /// When set, it is the whole report: every other check needs the
    /// configuration, so none ran. One counted problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// Who owns the Postgres database and where the accounts live. `None`
    /// on Turso.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable_state: Option<serde_json::Value>,
    /// How the index was read this run, and, when it could not be, why.
    pub index: IndexAccess,
    /// Per-domain diagnostics.
    pub domains: Vec<DomainDoctor>,
    /// Service lock and socket diagnostics.
    pub service: ServiceDoctor,
    /// Which `CRYSTALLINE_*` environment variables are active, `None` when
    /// none are.
    pub environment: Option<EnvironmentDoctor>,
    /// GitHub collaboration diagnostics, `None` when `github.enabled` is
    /// false.
    pub github: Option<GithubDoctor>,
    /// Embedding staleness summary, `None` when there is no index yet.
    pub embeddings: Option<serde_json::Value>,
    /// The contradiction check: the configured profile, its model, whether
    /// the model is downloaded, pending and failing pairs and a load failure
    /// when a running daemon answered `status`, and NLI checkpoints no
    /// profile uses now. Read from config and the model cache alone, so it is
    /// there whatever route the index took, even under a running daemon
    /// (plan correction 15: doctor never reads the index for this). Never a
    /// problem: `remaining_problems` is unchanged by it.
    pub contradictions: Option<serde_json::Value>,
    /// Lock folders in the model cache whose model is gone. `None` when there
    /// are none. Read from the filesystem alone, so it is there whatever route
    /// the index took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_locks: Option<ModelLocksDoctor>,
    /// The device the local embedding model runs on: the running daemon's
    /// own answer when one served this run and has the model loaded (so a
    /// load-time or runtime fallback to the CPU shows with its reason),
    /// otherwise the device a load would pick here, probed without loading
    /// it (see `crystalline_index::device::probe`). `None` for a remote
    /// provider and on a build without the local model stack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_device: Option<String>,
    /// The GPU add-on for the local models, on Windows x64: what keeps an
    /// installed one from being used, or that there is one. Never a problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_addon: Option<crate::gpu::doctor::GpuDoctor>,
    /// Onboarding trace for the Claude Code and Codex integrations
    /// `crystalline install` wires up. `None` when neither harness leaves
    /// any trace on disk at all: no settings/hooks file and no managed
    /// skill installed.
    pub harnesses: Option<Vec<HarnessDoctor>>,
    /// The skills served over MCP. Absent when doctor did not get that far
    /// (a configuration that does not load).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<SkillsDoctor>,
    /// What the Claude Desktop record says is wrong. Absent when there is
    /// no record. Warnings only: never counted, never fixed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_desktop: Option<ClaudeDesktopDoctor>,
    /// Provisioning diagnostics. `None` when no registered domain declares a
    /// `Provisioning` section at all.
    pub provisioning: Option<ProvisioningDoctor>,
    /// Rows whose domain nobody registers any more. `None` when the check
    /// did not run: a `--domain` run, no index yet, or no route to it.
    pub orphaned_rows: Option<OrphanedRowsDoctor>,
    /// Advisory tag-hygiene diagnostics. `None` when there is no index yet;
    /// present (possibly with an empty cluster list) once one exists.
    pub tags: Option<TagsDoctor>,
    /// Domain name findings. `None` when the check did not run: a `--domain`
    /// run, or no route to the index.
    pub names: Option<NamesDoctor>,
    /// A domain rename an earlier run left half done. `None` when no rename
    /// journal waits in the state directory.
    pub rename: Option<RenameDoctor>,
    /// Whether this report was produced with `--fix`.
    pub fix: bool,
    /// Every connected server; empty when none.
    pub sources: Vec<SourceDoctor>,
    /// Where a new domain without a folder is created. Never a problem.
    /// `None` when the configuration could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domains_root: Option<DomainsRootDoctor>,
    /// The Windows daemon task. `None` off Windows, and on a Windows machine
    /// the task does not concern (see `task_concerns_this_machine`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_task: Option<TaskDoctor>,
    /// Private state folders an old Claude Desktop extension left. After a
    /// merge, the ones still there.
    pub desktop_states: Vec<crate::desktop_state::DesktopState>,
    /// What `--merge-desktop-state` did. `None` without that flag.
    pub merge: Option<crate::desktop_state::MergeReport>,
    /// Said when doctor runs inside an app package: what it
    /// reads from the state folder comes from the package's private copy
    /// first. Absent outside a package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside_package: Option<String>,
    /// Why `--merge-desktop-state` stopped, such as a daemon from the
    /// private folder that still runs.
    pub merge_error: Option<String>,
    /// Registered domains whose names differ only in letter case, as
    /// pairs. Each is a warning, never a counted problem: both keep
    /// working, and the remedy is a rename the person chooses.
    pub case_twins: Vec<[String; 2]>,
    /// How this was installed, whether it is an official build and the
    /// update check: the running daemon's own facts when it answers, else
    /// this binary's and the cache file's. Never a problem.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateDoctor>,
    /// The texts the server kept when a co-editing room could not save,
    /// oldest first; only the `--domain` one's on a `--domain` run. Never a
    /// problem and never touched by `--fix`: each is the last copy of
    /// somebody's work, and only a person drops one (`crystalline kept
    /// drop`). One older than [`crate::kept::STALE_DAYS`] days is a warning.
    pub kept: Vec<KeptDoctor>,
    /// The agents of the loops this instance holds while `auth.mcp` is off,
    /// by name: their tokens open nothing until it is on. Empty when
    /// `auth.mcp` is on, when there are none, or when the accounts could not
    /// be read. A warning, never a counted problem.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents_need_auth_mcp: Vec<String>,
    /// The live agent tokens that end within 14 days
    /// ([`crystalline_service::rest::AGENT_TOKEN_WARN_SECS`]), soonest first:
    /// a runner that still holds one is refused from that day on. A
    /// warning, never a counted problem.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_tokens_ending: Vec<AgentTokenEnding>,
    /// The agents of the loops with no live token, by name: none of their
    /// runs is let in until one is issued. A warning, never a counted
    /// problem.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents_without_token: Vec<String>,
    /// Why the agents were not checked: on Postgres without an active
    /// instance doctor opens no accounts tables, since opening them would
    /// claim and migrate the database. `None` when they were checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents_not_checked: Option<String>,
    /// The Reflection pages a reflect run missed (a run of the domain
    /// started after the page fell due and ended without reconciling it),
    /// longest missed first: the daemon's answer when it holds the index,
    /// else read from the index this run opened. A page only overdue because
    /// the loop runs less often than its freshness is not among them. A
    /// warning, never a counted problem.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reflection_overdue: Vec<OverdueDoctor>,
}

/// A live agent token that ends within 14 days, in the `doctor` report.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AgentTokenEnding {
    /// The agent.
    pub agent: String,
    /// The token's id, which `agents revoke` names.
    pub token_id: i64,
    /// When it stops working, RFC 3339.
    pub expires_at: String,
    /// Seconds until then, on this machine's clock.
    pub expires_in_secs: i64,
    /// The agent holds another live token that ends later than this one:
    /// it was issued already, and only the runner has to take it up.
    pub newer_live: bool,
}

/// One Reflection page a reflect run missed, in the `doctor` report. The times are
/// seconds before this run, on the clock of whoever answered.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct OverdueDoctor {
    /// The domain whose Reflection holds the page.
    pub domain: String,
    /// The page's path inside `reflections/`.
    pub path: String,
    /// Its freshness as written.
    pub freshness: String,
    /// Seconds since it was last reconciled.
    pub last_checked_secs: i64,
    /// Seconds since the end of the first reflect run that missed it.
    pub missed_secs: i64,
    /// A person has it open in an editor, and its updates wait for the room.
    #[serde(default)]
    pub waiting: bool,
}

/// The overdue pages of an answer shaped like the `reflection_overdue`
/// control command's, only those of `only` when it names domains.
fn overdue_from(answer: &serde_json::Value, only: Option<&[String]>) -> Vec<OverdueDoctor> {
    let pages: Vec<OverdueDoctor> =
        serde_json::from_value(answer["pages"].clone()).unwrap_or_default();
    pages
        .into_iter()
        .filter(|page| only.is_none_or(|only| only.contains(&page.domain)))
        .collect()
}

/// The missed Reflection pages of the domains this run checks: from the
/// daemon when it holds the index, else from `store` for the file domains
/// whose Reflection is in effect (as the daemon asks `reflections_here`).
/// Nothing when neither answers; a domain whose pages cannot be read is
/// left out.
async fn check_overdue(
    daemon: bool,
    store: Option<&dyn Store>,
    targets: &[(String, DomainEntry)],
) -> Vec<OverdueDoctor> {
    let names: Vec<String> = targets.iter().map(|(name, _)| name.clone()).collect();
    if daemon {
        let answer = crystalline_service::ctl_routed(
            serde_json::json!({ "v": 1, "cmd": "reflection_overdue" }),
        )
        .await
        .ok()
        .flatten();
        return answer
            .map(|answer| overdue_from(&answer, Some(&names)))
            .unwrap_or_default();
    }
    let Some(store) = store else {
        return Vec::new();
    };
    let now = time::now().unix_seconds();
    let mut out = Vec::new();
    for (name, entry) in targets {
        let in_effect = entry.file_path().is_some_and(|root| {
            crystalline_index::reflection_effective(&root, std::iter::empty::<&str>())
        });
        if !in_effect {
            continue;
        }
        let Ok(Some(id)) = store.domain_id(name).await else {
            continue;
        };
        let Ok(clocks) = crystalline_service::engine::page_clocks_in(store, id, now).await else {
            continue;
        };
        for clock in clocks {
            if let Some(missed) = clock.timing.missed_secs {
                out.push(OverdueDoctor {
                    domain: name.clone(),
                    path: clock.path,
                    freshness: clock.freshness.written,
                    last_checked_secs: clock.timing.last_checked_secs,
                    missed_secs: missed,
                    waiting: false,
                });
            }
        }
    }
    out.sort_by_key(|page| std::cmp::Reverse(page.missed_secs));
    out
}

/// The missed pages section of the human report.
fn render_overdue(out: &mut String, pages: &[OverdueDoctor]) {
    use std::fmt::Write as _;
    if pages.is_empty() {
        return;
    }
    let _ = writeln!(out, "reflection pages:");
    for page in pages {
        let since = crate::cmd::humanize_duration(page.missed_secs.max(0).unsigned_abs());
        let checked = crate::cmd::humanize_duration(page.last_checked_secs.max(0).unsigned_abs());
        let waiting = if page.waiting {
            "; open in the editor, it waits for the room"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "  [warning] {}: {} was left by a reflect run that ended {since} ago (freshness {}, last checked {checked} ago){waiting}",
            page.domain, page.path, page.freshness
        );
    }
    let _ = writeln!(
        out,
        "  a run stopped at its item cap or failed before these pages: see crystalline reflect status, then run it again (crystalline reflect run)"
    );
}

/// The update section of the `doctor` report: the facts as `status`
/// reports them, and their two lines.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateDoctor {
    #[serde(flatten)]
    pub facts: crystalline_core::update::UpdateFacts,
    /// The install line and the update check line
    /// ([`crate::update::report_lines`]).
    #[serde(skip)]
    pub lines: [String; 2],
}

/// One kept text in the `doctor` report.
#[derive(Debug, Clone, Serialize)]
pub struct KeptDoctor {
    /// The id `crystalline kept show` and `drop` take.
    pub id: String,
    /// The domain the room belonged to.
    pub domain: String,
    /// Whose review draft it was kept from, `None` for the domain's own text.
    pub owner: Option<String>,
    /// Whether its domain was removed from this machine since.
    pub removed: bool,
    /// Whether this is an unfinished keep: a temporary file a keep left
    /// when its process stopped. It may be the only copy.
    pub unfinished: bool,
    /// `engram` or `reflection`.
    pub kind: crystalline_core::kept::KeptKind,
    /// The engram's file path in its domain, or the page's path inside
    /// `reflections/`.
    pub path: String,
    /// When it was kept, RFC 3339.
    pub kept_at: String,
    /// Its size in bytes.
    pub bytes: u64,
    /// The file it is in.
    pub file: String,
    /// Kept more than [`crate::kept::STALE_DAYS`] days ago.
    pub stale: bool,
    /// The human line's wording of what and when, kept off the JSON.
    #[serde(skip)]
    pub line: String,
}

/// The kept texts on this machine (only `domain_filter`'s when given), each
/// marked stale when it is older than [`crate::kept::STALE_DAYS`] days at
/// `now`. Read-only, whatever `--fix` says.
fn check_kept(
    found: Vec<crystalline_core::kept::KeptText>,
    domain_filter: Option<&str>,
    now: time::Stamp,
) -> Vec<KeptDoctor> {
    found
        .into_iter()
        .filter(|k| domain_filter.is_none_or(|d| k.domain == d))
        .map(|k| {
            let stale = now.since(k.kept_at) > time::days(crate::kept::STALE_DAYS);
            KeptDoctor {
                line: format!(
                    "{} {}, kept {}, {}",
                    k.id,
                    crate::kept::what(&k),
                    crate::kept::when(&k),
                    cmd::human_size(k.bytes)
                ),
                id: k.id.clone(),
                domain: k.domain.clone(),
                owner: k.owner.clone(),
                removed: k.removed,
                unfinished: k.unfinished,
                kind: k.kind,
                path: k.path.clone(),
                kept_at: k.kept_at.rfc3339_secs_z(),
                bytes: k.bytes,
                file: k.file.display().to_string(),
                stale,
            }
        })
        .collect()
}

/// The kept texts section of the human report.
fn render_kept(out: &mut String, kept: &[KeptDoctor]) {
    use std::fmt::Write as _;
    if kept.is_empty() {
        return;
    }
    let _ = writeln!(out, "kept texts:");
    for k in kept {
        if k.unfinished {
            let _ = writeln!(
                out,
                "  [warning] {}: a keep that never finished, perhaps the only copy of this text: {}",
                k.line, k.file
            );
        } else if k.stale {
            let _ = writeln!(
                out,
                "  [warning] {}, more than {} days ago: {}",
                k.line,
                crate::kept::STALE_DAYS,
                k.file
            );
        } else {
            let _ = writeln!(out, "  {}: {}", k.line, k.file);
        }
    }
    let _ = writeln!(
        out,
        "  a room could not save these; show one with crystalline kept show <id>, copy it back into its page or engram, then crystalline kept drop <id> (doctor never deletes them)"
    );
}

/// A rename journal waiting in the state directory: a domain rename an
/// earlier run left half done.
///
/// A journal that belongs to this machine's own index and configuration is
/// finished by the daemon when it starts and by the next plain command.
/// One recorded against another spelling of them (the database url or the
/// configuration path written differently since) is finished by nobody on
/// its own: the report names the command that finishes it, with the index
/// and configuration the journal recorded, and `--discard-rename` is the
/// explicit way to drop it. `--fix` never touches it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RenameDoctor {
    /// The local name the domain had.
    pub old: String,
    /// The local name it gets.
    pub new: String,
    /// Whether the rename leaves the MANIFEST and links alone.
    pub local_only: bool,
    /// The steps the rename already ran, in order.
    pub done: Vec<String>,
    /// The steps still to run, in order.
    pub remaining: Vec<String>,
    /// The index, configuration and state directory the journal records;
    /// `None` for a journal that does not say.
    pub owner: Option<String>,
    /// This machine's own index, configuration and state directory.
    pub this_machine: Option<String>,
    /// Whether the journal belongs to this machine's own index and
    /// configuration, so the daemon or the next plain command finishes it.
    pub belongs_here: bool,
    /// What to put back first, for a journal recorded against another
    /// spelling of this machine's configuration or database: the journal is
    /// finished only against this machine's own, so the spelling it recorded
    /// has to become this machine's own again.
    pub restore: Vec<String>,
    /// The command that finishes the rename, once `restore` is done; `None`
    /// when the journal can only be dropped with `--discard-rename`.
    pub finish: Option<String>,
    /// Whether `--discard-rename` deleted the journal in this run.
    pub discarded: bool,
    /// Why the journal could not be read or discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DoctorReport {
    /// Problems still unresolved after any `--fix` pass. `doctor` exits 1
    /// when this is nonzero, 0 otherwise.
    pub fn remaining_problems(&self) -> usize {
        let mut n = 0;
        // An index nobody could read is one problem, counted once for the
        // machine rather than once per domain: the cause is shared, and the
        // per-domain `index_checked` flags only record which checks it took
        // down with it. Counting it at all is what keeps the exit code
        // honest, since a partial report otherwise looks like a clean one.
        if matches!(self.index, IndexAccess::Unavailable { .. }) {
            n += 1;
        }
        n += usize::from(self.config_error.is_some());
        for d in &self.domains {
            if !d.path_exists || !d.manifest_present {
                n += 1;
            }
            n += usize::from(d.unknown_to_daemon);
            // A rebuild that never finished is a problem a person finishes by
            // re-running it: the domain is serving complete rows, but they are
            // the ones from before the rebuild, and nothing clears the marker
            // on its own.
            if d.rebuild_started.is_some() {
                n += 1;
            }
            n += d.orphans.len().saturating_sub(d.orphans_removed);
            n += d.unindexed.len();
            n += d.unsyncable.len();
            n += d.encoding_issues.len();
            n += d.duplicate_keys.iter().filter(|f| !f.fixed).count();
            n += d.second_blocks.iter().filter(|f| !f.fixed).count();
            n += d.stray_copies.iter().filter(|s| !s.fixed).count();
        }
        if self.service.lock_stale && !self.service.lock_removed {
            n += 1;
        }
        if self.service.socket_orphaned && !self.service.socket_removed {
            n += 1;
        }
        // A wedged daemon blocks every client until it is replaced, and a lock
        // held by something unidentifiable blocks them with no automatic way
        // out at all. Both are problems until they are gone.
        if self.service.daemon_unresponsive && !self.service.daemon_dislodged {
            n += 1;
        }
        if self.service.holder_unknown.is_some() {
            n += 1;
        }
        // Not being connected to GitHub is not itself a problem (an
        // unconnected machine is a normal, expected state); missing or
        // corrupt origin state for an already-connected team domain is.
        if let Some(g) = &self.github {
            for o in &g.origins {
                // An env-defined team domain with no origin state bootstraps
                // itself when the daemon connects, so it is not a problem; a
                // config-file domain with no state genuinely is.
                if !o.state_present && !o.env_defined {
                    n += 1;
                }
                n += o.base_mismatches.len();
            }
            if g.app.as_ref().is_some_and(|a| a.problem.is_some()) {
                n += 1;
            }
        }
        // A harness that was never installed is not a problem; an
        // unparseable settings/hooks file or MCP file for one that was is,
        // and so is an MCP entry install would rewrite. A receipt
        // version skew and a retired leftover skill are never counted here:
        // both self-heal, the skew at the next session start and the
        // leftover at the next `crystalline install`, so neither should fail
        // doctor's exit code on a machine that fixes itself.
        if let Some(harnesses) = &self.harnesses {
            n += harnesses
                .iter()
                .filter(|h| {
                    h.settings_parse_error.is_some()
                        || h.mcp_parse_error.is_some()
                        || h.mcp_entry.as_deref() == Some("ours-older")
                })
                .count();
        }
        // Skills an uninstalled harness left where an installed one still
        // reads them keep loading, even after a deny, until a reconcile
        // retires them.
        if let Some(p) = &self.provisioning {
            n += p.stranded.len();
        }
        // Rows whose domain is gone count only while something can be done
        // about them: a collectable set nobody has collected yet. A virtual
        // domain's rows, and every row on a read-only instance, are reported
        // and never counted - no `--fix` collects them, so counting them
        // would fail doctor forever over a state that has no remedy here.
        // An empty row left behind is a warning, not counted: it only holds
        // a name against a rename or an adoption, and the line says `--fix`
        // drops it.
        if let Some(o) = &self.orphaned_rows {
            n += o
                .domains
                .iter()
                .filter(|d| d.collectable && !d.collected)
                .count();
        }
        // A link spelled with a name only this machine uses breaks for every
        // colleague who reads it, and `--fix` respells it: one problem per
        // file until then. A file whose fix already waits in a review draft
        // is done as far as `--fix` goes. The other name findings are
        // warnings and hints.
        if let Some(names) = &self.names {
            let files: HashSet<(&str, &str)> = names
                .local_spellings
                .iter()
                .filter(|s| !s.in_draft)
                .map(|s| (s.domain.as_str(), s.path.as_str()))
                .collect();
            n += files.len();
            // A rename the MANIFEST made leaves the links on the old name
            // until someone finishes or keeps it: one problem per domain.
            n += names.rename_pending.len();
        }
        // A rename journal nobody finishes on their own: it was recorded
        // against another index or configuration than the ones this machine
        // opens now, and its domain stays half moved until a person runs the
        // command the report names or discards it.
        if let Some(r) = &self.rename
            && !r.discarded
            && (!r.belongs_here || r.error.is_some())
        {
            n += 1;
        }
        // Provisioning never contributes here, the same stance environment
        // takes: an undecided domain is a normal state awaiting a person's
        // answer, and drift, edited and orphaned rows all self-heal at the
        // next `crystalline provision` (edited rows are left alone by
        // design, never "fixed").
        // A connected server that does not answer, or whose sign-in no
        // longer works, is one problem each: its domains are unavailable
        // until it answers again.
        n += self.sources.iter().filter(|s| s.problem.is_some()).count();
        // A task that does not run for this user leaves Claude Desktop with no
        // way to start the daemon, until `--fix` registers one.
        if let Some(task) = &self.daemon_task
            && task.is_problem()
        {
            n += 1;
        }
        // Each private state is knowledge that is not where this machine
        // reads it, until the merge.
        n += self.desktop_states.len();
        // A name the two sides mean differently waits for the person.
        n += self
            .merge
            .as_ref()
            .map_or(0, |m| m.conflicts.len() + m.not_moved.len());
        n += usize::from(self.merge_error.is_some());
        // Kept texts never count: no `--fix` resolves one, so counting them
        // would fail doctor until a person drops each, and an old one is a
        // warning in its section instead.
        n
    }
}

/// Run every check, applying fixes when `fix` is set.
pub async fn run(
    domain_filter: Option<&str>,
    fix: bool,
    discard_rename: bool,
    merge_desktop_state: bool,
    config_override: Option<&Path>,
    db_override: Option<&Path>,
) -> Result<DoctorReport> {
    if merge_desktop_state {
        if crystalline_service::runs_in::PackageContext::here().is_packaged() {
            anyhow::bail!(
                "--merge-desktop-state runs only outside Claude Desktop: run it in a terminal, with Claude Desktop closed"
            );
        }
        if db_override.is_some() {
            anyhow::bail!(
                "--merge-desktop-state merges into this machine's own index: leave out --db"
            );
        }
        if domain_filter.is_some() {
            anyhow::bail!(
                "--merge-desktop-state merges every domain of Claude Desktop's state: leave out --domain"
            );
        }
    }
    // The crystalline.old.exe the zip update steps leave beside the exe goes
    // once nothing runs it (S22); best effort and silent.
    if cfg!(windows)
        && let Some(exe) = crystalline_service::update::detect_here().exe
    {
        let _ = crate::update_windows::remove_old_exe(&exe);
    }
    // A domain filter nobody registers fails before anything is fixed.
    // On Postgres the registrations are read from the configuration
    // document without the lock (a report never owns the database).
    // A configuration that does not load is the report's one finding, not
    // an exit: every check below needs it, so none runs and nothing is fixed.
    let early = match crystalline_service::config_for_report(config_override).await {
        Ok(loaded) => loaded,
        Err(e) => {
            return Ok(DoctorReport {
                config_error: Some(format!("{e:#}")),
                fix,
                ..DoctorReport::default()
            });
        }
    };
    select_domains(&early.effective, domain_filter)?;
    // On Postgres another machine's instance owns the database: nothing is
    // fixed from here (spec section L).
    if fix {
        crystalline_service::refuse_fix_when_owned(&early.effective).await?;
    }
    let db = cmd::db_path(db_override)?;
    // What this shell would have started, compared with the daemon's own
    // facts. Only without an override: a --config or --db names another file
    // on purpose.
    let client = (config_override.is_none() && db_override.is_none()).then(|| {
        crystalline_service::shaping::ClientView::of(
            &early,
            crystalline_service::shaping::shaping_set_here(),
        )
    });

    // Ahead of the store, deliberately. A wedged daemon holds the index
    // database as well as the service lock, so opening the store first would
    // fail with a locking error before `--fix` ever got the chance to dislodge
    // the process causing it - the one state where doctor matters most.
    let mut service = check_service(fix, client.as_ref()).await?;

    // The merge comes next, for the reason the collection below gives: the
    // import opens the real index itself (or asks the daemon), so doctor must
    // not hold its own handle yet. Running first also lets every later check
    // see the merged domains.
    let mut desktop_states = crate::desktop_state::scan_here();
    let mut merge = None;
    let mut merge_error = None;
    if merge_desktop_state {
        let today = time::today_utc();
        let mut merged = crate::desktop_state::MergeReport::default();
        for state in &desktop_states {
            if let Err(e) =
                crate::desktop_state::merge_into(state, config_override, today, &mut merged).await
            {
                merge_error = Some(format!("{e:#}"));
                break;
            }
        }
        merge = Some(merged);
        desktop_states = crate::desktop_state::scan_here();
    }

    // The single load chokepoint, after the merge so it sees what the merge
    // registered: the effective config drives every target and the db
    // factory. The whole `LoadedConfig` stays in scope so a later milestone
    // can surface the environment overlay in the report.
    let loaded = crystalline_service::config_for_report(config_override).await?;
    let cfg = &loaded.effective;
    let targets = select_domains(cfg, domain_filter)?;

    // Ahead of doctor's own store, and deliberately: the collection needs the
    // index too, and it asks the daemon first or opens the file itself. Doing
    // it while doctor holds its own handle (and its own lock, taken a few
    // lines below and held to the end of the pass) would be a second opener
    // of the same file waiting on the first.
    let orphaned_rows = check_orphaned_rows(
        domain_filter,
        fix,
        config_override,
        db_override,
        &db,
        cfg.database().backend,
    )
    .await;

    // After the collection, which frees the names of the rows it drops, and
    // before doctor's own store for the same reason the collection comes
    // first: the names check asks the daemon or opens the index itself.
    let names = check_names(
        domain_filter,
        fix,
        config_override,
        db_override,
        &db,
        cfg.database().backend,
    )
    .await;

    // The index read, socket-first, in the same shape `sync_dispatch` uses. A
    // healthy daemon holds the index file, so asking it for the stamps is the
    // only way the ordinary case (a diagnosis run while the service is up)
    // gets a report at all. Probed after `check_service` and never before it:
    // a `--fix` that just dislodged a wedged holder has already run, so this
    // answer is the current one and the ordering above is preserved.
    let bypassed = !crystalline_service::use_daemon(db_override, config_override);
    let mut daemon_stamps = if bypassed {
        None
    } else {
        daemon_file_stamps(domain_filter).await
    };

    let mut index = IndexAccess::Absent;
    let mut store = None;
    if daemon_stamps.is_some() {
        index = IndexAccess::Daemon;
    } else if crystalline_service::runs_in::PackageContext::here().is_packaged() {
        // Inside an app package the index is never opened here: the open
        // would create a private write-ahead log and ownership record.
        index = IndexAccess::Unavailable {
            reason: crystalline_service::client::packaged_local_engine_refusal(),
        };
    } else if db.is_file() {
        // By the CLI rule on Postgres: a report never claims the database
        // and never opens it; `--fix` claims it or is refused (spec section
        // L).
        match crystalline_service::open_store_for_command(cfg, Some(&db), false).await {
            Ok(opened) => {
                index = IndexAccess::Direct;
                store = Some(opened);
            }
            Err(e) if crystalline_service::claim::refused_by_cli_rule(&e) => {
                index = IndexAccess::Unavailable {
                    reason: e.to_string(),
                };
            }
            // Not an abort. Every check that does not need the index still
            // runs below, and the reason travels in the report as guidance.
            Err(e) => {
                index = IndexAccess::Unavailable {
                    reason: index_unavailable_reason(
                        &crystalline_service::instance::IndexLocation::of(cfg, &db),
                        &e.to_string(),
                        &service,
                        bypassed,
                    ),
                };
            }
        }
    }
    // Lock once for the whole diagnostic pass: a one-shot CLI command has no
    // concurrent store users, and the helpers take a plain `&dyn Store`.
    let guard = match &store {
        Some(s) => Some(s.lock().await),
        None => None,
    };
    let store_ref: Option<&dyn Store> = guard.as_ref().map(|g| &**g as &dyn Store);

    // The rebuild markers, read once for the whole run rather than per domain.
    // Only the direct route can read them: the daemon's doctor answer carries
    // file stamps and nothing else, so a daemon-served run leaves the field
    // absent rather than reporting a rebuild that is not there.
    let mut rebuild_markers: HashMap<String, (String, Option<String>)> = HashMap::new();
    if let Some(store) = store_ref
        && let Ok(stats) = store.domain_stats().await
    {
        for d in stats {
            if let Some(started) = d.rebuild_started {
                rebuild_markers.insert(d.name, (started, d.rebuild_kind));
            }
        }
    }

    let private_copy = crystalline_service::desktop_state::own_private_state();
    let mut domains = Vec::with_capacity(targets.len());
    for (name, entry) in &targets {
        // Taken out of the daemon's answer rather than borrowed, so each
        // domain's stamps are consumed once. A file domain the daemon knows
        // but has no rows for is an empty set, which is exactly what the
        // direct path produces for an unsynced domain. One that is not in
        // the answer at all is a domain the daemon does not serve.
        let stamps = match daemon_stamps.as_mut() {
            None => DaemonStamps::NotAsked,
            Some(by_domain) => by_domain
                .remove(name)
                .map_or(DaemonStamps::NotServed, DaemonStamps::Served),
        };
        let mut d = check_domain(
            name,
            entry,
            store_ref,
            stamps,
            rebuild_markers.get(name).cloned(),
            fix,
            cfg.read_only(),
        )
        .await?;
        d.in_private_copy = d.unknown_to_daemon
            && private_copy
                .as_ref()
                .is_some_and(|state| state.domain_names.contains(name));
        domains.push(d);
    }

    let environment = check_environment(&loaded.overlay);

    let mut github = if cfg.github_enabled() {
        Some(check_github(cfg, &loaded.overlay, &targets).await?)
    } else {
        None
    };

    let embeddings = match store_ref {
        Some(store) => Some(embedding_summary(store, cfg).await?),
        None => None,
    };
    // One probe for both local models: each opens a Metal device, and the
    // contradiction model runs on the same pick as the embedding model.
    let embedding_local = cfg
        .embeddings
        .as_ref()
        .is_none_or(|e| e.provider.trim() == "local");
    let contradictions_on =
        crystalline_index::nli::NliProfile::from_setting(cfg.evolve_contradictions()).is_some();
    let probed_device = (embedding_local || contradictions_on)
        .then(|| probe_device(cfg))
        .flatten()
        .map(|d| d.to_string());

    // Only when a daemon already answered this run's file stamps: reusing
    // that daemon's own numbers is one extra round trip on the route that
    // already has one, never a second blind probe on the direct or absent
    // routes, and the contradictions row never opens the index itself (plan
    // correction 15).
    let daemon_status = if matches!(index, IndexAccess::Daemon) {
        crystalline_service::ctl_if_running(serde_json::json!({ "v": 1, "cmd": "status" }))
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    // Whether MCP over HTTP needs sign-in: the running daemon's answer, or
    // the one the configured address gives.
    let auth_mcp = crate::cmd::auth_mcp_of(daemon_status.as_ref(), cfg);
    service.auth_mcp = Some(auth_mcp.display());
    // Who may use a domain connected through the App is learned by the
    // daemon; it says since when GitHub has not answered.
    if let Some(app) = github.as_mut().and_then(|g| g.app.as_mut()) {
        note_role_lookup_outage(app, daemon_status.as_ref());
    }
    // Claude Desktop's second state, compared with what the daemon serves,
    // when this run reached the daemon.
    if let Some(registered) = daemon_status
        .as_ref()
        .and_then(|status| status["registered"].as_array())
    {
        let registered: Vec<String> = registered
            .iter()
            .filter_map(|n| n.as_str().map(str::to_string))
            .collect();
        for state in &mut desktop_states {
            state.compare_with(&registered);
        }
    }
    // On Windows the add-on decides too, for both models. The daemon
    // had its chance to answer above, so nothing asks it again.
    let addon = if embedding_local || contradictions_on {
        let runs = matches!(index, IndexAccess::Daemon)
            || service.holder_unknown.is_some()
            || instance::read_lock_info().is_some_and(|i| instance::process_alive(i.pid));
        crate::gpu::doctor::look(config_override, cfg, daemon_status.as_ref(), runs).unwrap_or_else(
            |err| {
                // A report without this part is better than none.
                tracing::warn!("the GPU add-on could not be looked at: {err:#}");
                None
            },
        )
    } else {
        None
    };
    let crate::gpu::doctor::Look {
        embedding: addon_device,
        contradiction: addon_contradiction_device,
        said: gpu_addon,
    } = addon.unwrap_or_default();

    // The daemon's loaded model wins over the probe: only it knows about a
    // warm-up or runtime failure on the GPU.
    let embedding_device = live_device(
        daemon_status.as_ref().map(|d| &d["embeddings"]),
        addon_device.or_else(|| probed_device.clone()),
    )
    .filter(|_| embedding_local);
    let contradictions = Some(contradiction_summary(
        cfg,
        daemon_status.as_ref(),
        addon_contradiction_device
            .or(probed_device)
            .filter(|_| contradictions_on),
    ));

    let model_locks = check_model_locks(fix, cfg.read_only());

    let harnesses = check_harnesses(cfg);
    let claude_desktop = check_claude_desktop();

    // Skill engram digests from a daemon that is already running (no
    // takeover, no spawn), so their copies count and the skill count holds
    // them; without one every copy counts as current. An override names
    // another store than the daemon's, so it is not asked: `None` there,
    // `Some(None)` when it was asked and none answered.
    let listing = if bypassed {
        None
    } else {
        Some(crystalline_service::served_skills(&[], SERVED_SKILLS_WAIT).await)
    };
    let engram_skills = match &listing {
        Some(Some(skills)) => provision::EngramSkills::Known(skills.clone()),
        _ => provision::EngramSkills::Unknown,
    };
    let provisioning = check_provisioning(cfg, &loaded.overlay, &targets, &engram_skills)?;
    let skills = Some(check_skills(
        cfg,
        &engram_skills,
        matches!(listing, Some(None)),
        crate::skill_delivery::anthropic_base_url_set(),
    ));

    let tags = check_tags(store_ref, cfg).await?;

    let rename = check_rename_journal(discard_rename);

    // An override names an exact config and index, so doctor checks this
    // machine's own state alone, as status does.
    let sources = if config_override.is_none() && db_override.is_none() {
        check_sources(cfg).await
    } else {
        Vec::new()
    };

    let daemon_task = check_task(fix);

    let kept = check_kept(crate::kept::scan_here(), domain_filter, time::now());
    let case_twins = check_case_twins(cfg);
    let AgentsCheck {
        need_auth_mcp: agents_need_auth_mcp,
        tokens,
        not_checked: agents_not_checked,
    } = check_agents(cfg, matches!(index, IndexAccess::Daemon), auth_mcp.on).await;
    let AgentTokenFindings {
        ending: agent_tokens_ending,
        without_token: agents_without_token,
    } = tokens;
    let reflection_overdue =
        check_overdue(matches!(index, IndexAccess::Daemon), store_ref, &targets).await;

    // Only an active daemon answers the file-stamp request (a standby
    // refuses ctl commands), so a daemon route means an active one.
    let role = if matches!(index, IndexAccess::Daemon) {
        "active"
    } else {
        "none"
    };
    let durable_state = cmd::durable_state_block(cfg, role, config_override)
        .await
        .map(|(_, v)| v);

    // The daemon's own update facts, as status asks them; an override
    // names files, not the daemon, so it reads this binary's and the
    // cache file's.
    let (facts, lines) =
        crate::update::report_for(cfg, config_override.is_none() && db_override.is_none()).await;
    let update = Some(UpdateDoctor { facts, lines });

    Ok(DoctorReport {
        config_error: None,
        durable_state,
        index,
        domains_root: check_domains_root(&loaded),
        domains,
        service,
        environment,
        github,
        embeddings,
        contradictions,
        model_locks,
        embedding_device,
        gpu_addon: Some(gpu_addon).filter(|said| said.lines().next().is_some()),
        harnesses,
        skills,
        claude_desktop,
        provisioning,
        orphaned_rows,
        tags,
        names,
        rename,
        fix,
        sources,
        daemon_task,
        desktop_states,
        merge,
        inside_package: crystalline_service::desktop_state::packaged_read_line(),
        merge_error,
        kept,
        case_twins,
        update,
        agents_need_auth_mcp,
        agent_tokens_ending,
        agents_without_token,
        agents_not_checked,
        reflection_overdue,
    })
}

/// Where new domains are created ([`DoctorReport::domains_root`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainsRootDoctor {
    /// The root, expanded.
    pub path: String,
    /// Where the value comes from: `default`, `config` or `environment`.
    pub source: String,
    /// Whether the root lies in a folder macOS privacy protection guards
    /// (Documents, Desktop, Downloads). Always false off macOS.
    pub protected: bool,
    /// Whether `domains_root` will be set to `~/Documents/Crystalline` at
    /// the next start or registration, because this configuration's domains
    /// live there and it was not checked yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pin_pending: bool,
    /// Whether the configuration makes this instance read-only
    /// (`service.read_only`): its start then never pins, so a pending pin is
    /// set by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// The configuration file to edit by hand: set only on a read-only
    /// instance in file mode, where `crystalline config set` is refused too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_file: Option<String>,
}

/// Where new domains are created and why, read only: doctor never pins and
/// never creates the folder.
fn check_domains_root(
    loaded: &crystalline_service::overlay::LoadedConfig,
) -> Option<DomainsRootDoctor> {
    use crystalline_core::config::root_pin::{self, PinRecord};
    let persisted = loaded.persisted_view().ok()?.into_owned();
    let from_env = loaded
        .overlay
        .apply(&GlobalConfig::default())
        .domains_root
        .is_some();
    let source = if from_env {
        "environment"
    } else if persisted.domains_root.is_some() {
        "config"
    } else {
        "default"
    };
    let key = root_pin::config_key(match loaded.mode {
        crystalline_service::overlay::ConfigMode::File => Some(loaded.path.as_path()),
        crystalline_service::overlay::ConfigMode::Document => None,
    });
    let checked = crystalline_core::config::state_dir()
        .ok()
        .is_some_and(|dir| PinRecord::load(&dir).0.checked(&key));
    let path = loaded.effective.domains_root();
    let read_only = loaded.effective.read_only();
    Some(DomainsRootDoctor {
        path: path.display().to_string(),
        source: source.to_string(),
        protected: crystalline_core::config::in_protected_user_folder(&path),
        pin_pending: !checked && root_pin::is_due_here(&persisted),
        read_only,
        config_file: (read_only
            && matches!(loaded.mode, crystalline_service::overlay::ConfigMode::File))
        .then(|| loaded.path.display().to_string()),
    })
}

/// The note for a domains root at `path`, a folder macOS privacy protection
/// guards.
pub fn protected_root_note(path: &str) -> String {
    format!(
        "New domains are created under {path}, which macOS privacy protection guards. To create new ones under ~/.crystalline, run `crystalline config set domains_root ~/.crystalline`. Existing domains stay where they are."
    )
}

/// The note for a pin that has not run yet.
pub const PIN_PENDING_NOTE: &str = "domains_root will be set to ~/Documents/Crystalline at the next start, so new domains land beside the existing ones.";

/// The note for a pin that has not run yet on a read-only instance, whose
/// start never pins: in file mode `crystalline config set` is refused as
/// well, so the note names the file to edit (`config_file`); in document
/// mode the operator's `config set` is taken.
pub fn pin_by_hand_note(config_file: Option<&str>) -> String {
    let how = match config_file {
        Some(file) => format!("add `domains_root: ~/Documents/Crystalline` to {file}"),
        None => "run `crystalline config set domains_root ~/Documents/Crystalline`".to_string(),
    };
    format!(
        "This instance is read-only, so its start does not set domains_root. To keep new domains beside the existing ones, {how}."
    )
}

fn render_domains_root(out: &mut String, root: &DomainsRootDoctor) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "domains root: {} ({})", root.path, root.source);
    if root.pin_pending {
        let note = if root.read_only {
            pin_by_hand_note(root.config_file.as_deref())
        } else {
            PIN_PENDING_NOTE.to_string()
        };
        let _ = writeln!(out, "  {note}");
    }
    if root.protected {
        let _ = writeln!(out, "  {}", protected_root_note(&root.path));
    }
}

/// The note for [`DoctorReport::agents_not_checked`] on Postgres without an
/// active instance.
const AGENTS_NOT_CHECKED_ON_POSTGRES: &str =
    "not checked: on Postgres the agents are read only while an instance is running";

/// What doctor found about the agents of the loops.
#[derive(Debug, Default)]
struct AgentsCheck {
    /// Every agent, by name, while `auth.mcp` is off
    /// ([`DoctorReport::agents_need_auth_mcp`]); empty while it is on.
    need_auth_mcp: Vec<String>,
    /// Their tokens, whatever `auth.mcp` says.
    tokens: AgentTokenFindings,
    /// Why nothing was read ([`DoctorReport::agents_not_checked`]).
    not_checked: Option<String>,
}

/// The agent tokens doctor warns about.
#[derive(Debug, Default)]
struct AgentTokenFindings {
    /// Live tokens that end within 14 days, soonest first.
    ending: Vec<AgentTokenEnding>,
    /// Agents with no live token, by name.
    without_token: Vec<String>,
}

/// The agents of the loops this instance holds: their names while `auth.mcp`
/// is off (see [`DoctorReport::agents_need_auth_mcp`]) and their tokens that
/// end soon or are missing. Reads the accounts only when they exist; a file
/// that is not there is not made, and one that cannot be read says nothing.
/// On Postgres they are read only while an active instance (`daemon`) holds
/// the database: by the CLI rule a report never opens it, because the open
/// would claim the database and migrate it.
///
/// `auth_mcp` is the effective value ([`crate::cmd::auth_mcp_of`]).
async fn check_agents(cfg: &GlobalConfig, daemon: bool, auth_mcp: bool) -> AgentsCheck {
    if cfg.database().backend == DatabaseBackend::Postgres && !daemon {
        return AgentsCheck {
            not_checked: Some(AGENTS_NOT_CHECKED_ON_POSTGRES.to_string()),
            ..AgentsCheck::default()
        };
    }
    let store = match crystalline_service::existing_accounts_for_cli(cfg).await {
        Ok(Some(store)) => store,
        Ok(None) => return AgentsCheck::default(),
        Err(e) => {
            tracing::debug!("the agents check could not read the accounts: {e:#}");
            return AgentsCheck::default();
        }
    };
    let agents = match store.agents().await {
        Ok(agents) => agents,
        Err(e) => {
            tracing::debug!("the agents check could not read the agents: {e:#}");
            return AgentsCheck::default();
        }
    };
    AgentsCheck {
        need_auth_mcp: if auth_mcp {
            Vec::new()
        } else {
            agents.iter().map(|agent| agent.name.clone()).collect()
        },
        tokens: agent_token_findings(&agents, time::now()),
        not_checked: None,
    }
}

/// The live tokens of `agents` that end within
/// [`crystalline_service::rest::AGENT_TOKEN_WARN_SECS`] of `now`, soonest
/// first, and the agents with no live token. A disabled agent opens nothing
/// whatever its tokens, so it is left out.
fn agent_token_findings(
    agents: &[crystalline_service::rest::Agent],
    now: time::Stamp,
) -> AgentTokenFindings {
    use crystalline_service::rest::{
        AGENT_TOKEN_WARN_SECS, AgentTokenState, agent_token_secs_left,
    };
    let mut found = AgentTokenFindings::default();
    for agent in agents.iter().filter(|agent| !agent.disabled) {
        // A live token ends after `now`; one whose time does not read is
        // left out of the warning but still counts as live.
        let live: Vec<(&crystalline_service::rest::AgentToken, Option<i64>)> = agent
            .tokens
            .iter()
            .filter(|token| token.state == AgentTokenState::Live)
            .map(|token| (token, agent_token_secs_left(&token.expires_at, now)))
            .filter(|(_, left)| left.is_none_or(|left| left > 0))
            .collect();
        if live.is_empty() {
            found.without_token.push(agent.name.clone());
            continue;
        }
        for (token, left) in &live {
            let Some(left) = *left else { continue };
            if left > AGENT_TOKEN_WARN_SECS {
                continue;
            }
            let newer_live = live
                .iter()
                .any(|(_, other)| other.is_none_or(|other| other > left));
            found.ending.push(AgentTokenEnding {
                agent: agent.name.clone(),
                token_id: token.id,
                expires_at: token.expires_at.clone(),
                expires_in_secs: left,
                newer_live,
            });
        }
    }
    found.ending.sort_by_key(|t| t.expires_in_secs);
    found
}

/// The warning for a live agent token that ends within 14 days: issue a new
/// one and revoke this one, or, when a newer one was issued, see that the
/// runner uses it and revoke this one.
fn ending_token_line(token: &AgentTokenEnding) -> String {
    let day = token.expires_at.get(..10).unwrap_or(&token.expires_at);
    let when = match token.expires_in_secs / 86_400 {
        0 => "in less than a day".to_string(),
        1 => "in 1 day".to_string(),
        n => format!("in {n} days"),
    };
    let (agent, id) = (&token.agent, token.token_id);
    if token.newer_live {
        format!(
            "[warning] token {id} of agent '{agent}' ends on {day} ({when}) and the agent holds a newer token: see that its runner uses the newer one, then revoke this one with 'crystalline agents revoke {agent} {id}'"
        )
    } else {
        format!(
            "[warning] token {id} of agent '{agent}' ends on {day} ({when}), and its runs are refused from then on: issue another with 'crystalline agents token {agent}', give it to the runner, then revoke this one with 'crystalline agents revoke {agent} {id}'"
        )
    }
}

/// The warning for an agent of the loops with no live token.
fn no_token_line(agent: &str) -> String {
    format!(
        "[warning] agent '{agent}' has no live token, so every run of it is refused: issue one with 'crystalline agents token {agent}' and give it to the runner, or remove the agent with 'crystalline agents remove {agent}'"
    )
}

/// The warning for agents of the loops on an instance with `auth.mcp` off.
fn agents_line(names: &[String]) -> String {
    let (count, them) = match names.len() {
        1 => ("1 agent".to_string(), "its token opens"),
        n => (format!("{n} agents"), "their tokens open"),
    };
    format!(
        "[warning] this instance has {count} of the loops ({}) and auth.mcp is off, so {them} nothing: turn it on with 'crystalline config set auth.mcp true' (or CRYSTALLINE_AUTH_MCP=true) and restart the server",
        names.join(", ")
    )
}

/// The rename journal waiting in this machine's state directory, compared
/// with this machine's own index and configuration; with `discard`, deleted
/// (only while this process can take the state directory, so a daemon
/// running the journal is never cut off). Never an error: a journal that
/// cannot be read is reported as such.
fn check_rename_journal(discard: bool) -> Option<RenameDoctor> {
    let state_dir = config::state_dir().ok()?;
    let pending = match crystalline_service::pending_rename(&state_dir) {
        Ok(Some(pending)) => pending,
        Ok(None) => return None,
        Err(e) => {
            return Some(RenameDoctor {
                error: Some(e.to_string()),
                ..RenameDoctor::default()
            });
        }
    };
    let here = crystalline_service::machine_rename_owner();
    let mut report = rename_doctor(&pending, here.as_ref().ok());
    if let Err(e) = &here {
        report.error = Some(format!(
            "this machine's own index could not be named: {e:#}"
        ));
    }
    if discard {
        match crystalline_service::discard_rename_journal() {
            Ok(_) => report.discarded = true,
            Err(e) => report.error = Some(format!("{e:#}")),
        }
    }
    Some(report)
}

/// [`RenameDoctor`] for `pending`, set against `here`, this machine's own
/// index, configuration and state directory when they could be named.
fn rename_doctor(
    pending: &crystalline_service::PendingRename,
    here: Option<&crystalline_service::RenameOwner>,
) -> RenameDoctor {
    // Both sides spelled canonically as of now, so a journal or an owner
    // recorded before a file existed compares as the engine compares it.
    let recorded = pending.owner.as_ref().map(|o| o.normalized());
    let here_now = here.map(|h| h.normalized());
    let here = here_now.as_ref();
    let belongs_here = matches!((&recorded, here), (Some(owner), Some(here)) if owner == here);
    let local = if pending.local_only { " --local" } else { "" };
    // A respell finishes a rename the MANIFEST made, which `--fix` runs.
    let plain = if pending.respell_only {
        "crystalline doctor --fix".to_string()
    } else {
        format!(
            "crystalline domain rename {} {}{local}",
            pending.old, pending.new
        )
    };
    // Only this machine's own index and configuration ever finish a
    // journal, so one recorded against another spelling of them is finished
    // by putting that spelling back, never by a command pointed at it. What
    // cannot be put back that way (another state directory, or a Turso file
    // that is not this state directory's own index) can only be dropped.
    let (finish, restore) = if belongs_here {
        (Some(plain), Vec::new())
    } else {
        match (&recorded, here) {
            (Some(owner), Some(here)) if owner.state_dir == here.state_dir => {
                let mut restore = Vec::new();
                let mut restorable = true;
                if owner.config != here.config {
                    match &owner.config {
                        Some(config) => restore.push(format!(
                            "point CRYSTALLINE_CONFIG at {config}, or put the configuration back \
                             there"
                        )),
                        None => restorable = false,
                    }
                }
                if !owner.same_index(here) {
                    match owner.index.as_deref() {
                        // A Postgres index is named by its host and database,
                        // which the configuration's url chooses.
                        Some(index) if !Path::new(index).is_absolute() => restore.push(format!(
                            "set database.url (or CRYSTALLINE_DATABASE_URL) back to the database \
                             at {index}"
                        )),
                        _ => restorable = false,
                    }
                }
                if restorable {
                    (Some(plain), restore)
                } else {
                    (None, Vec::new())
                }
            }
            _ => (None, Vec::new()),
        }
    };
    RenameDoctor {
        old: pending.old.clone(),
        new: pending.new.clone(),
        local_only: pending.local_only,
        done: pending.done.iter().map(|s| s.name().to_string()).collect(),
        remaining: pending
            .remaining
            .iter()
            .map(|s| s.name().to_string())
            .collect(),
        owner: pending.owner.as_ref().map(|o| o.describe()),
        this_machine: here.map(|h| h.describe()),
        belongs_here,
        restore,
        finish,
        discarded: false,
        error: None,
    }
}

/// The rename journal section of the human report.
fn render_rename(out: &mut String, r: &RenameDoctor) {
    use std::fmt::Write as _;
    let _ = writeln!(out, "rename:");
    if r.old.is_empty() {
        if let Some(error) = &r.error {
            let _ = writeln!(out, "  [problem] {error}");
        }
        return;
    }
    let steps = |list: &[String]| {
        if list.is_empty() {
            "none".to_string()
        } else {
            list.join(", ")
        }
    };
    let what = format!(
        "the rename of '{}' to '{}' is half done: done {}; still to run {}",
        r.old,
        r.new,
        steps(&r.done),
        steps(&r.remaining)
    );
    if r.discarded {
        let _ = writeln!(
            out,
            "  [discarded] {what}. The journal is gone; the steps already done stay as they are, \
             so finish or undo them by hand"
        );
        return;
    }
    if r.belongs_here {
        let _ = writeln!(
            out,
            "  [warning] {what}. The daemon finishes it when it starts, and so does the next \
             command run without --db and --config"
        );
        let _ = writeln!(
            out,
            "  crystalline doctor --discard-rename would drop it instead and leave it half moved"
        );
    } else {
        let _ = writeln!(
            out,
            "  [problem] {what}. It belongs to {}, and this machine now opens {}, so nothing \
             finishes it on its own",
            r.owner.as_deref().unwrap_or("no recorded index"),
            r.this_machine
                .as_deref()
                .unwrap_or("an index that could not be named")
        );
        for step in &r.restore {
            let _ = writeln!(out, "  first: {step}");
        }
        if let Some(finish) = &r.finish {
            let _ = writeln!(out, "  run: {finish}");
        }
        let _ = writeln!(
            out,
            "  or drop it with: crystalline doctor --discard-rename (the steps already done stay \
             as they are)"
        );
    }
    if let Some(error) = &r.error {
        let _ = writeln!(out, "  [problem] {error}");
    }
}

/// The domain name findings, asked of the daemon that owns the index and
/// otherwise of a directly opened one, the same shape
/// [`check_orphaned_rows`] takes; with `fix`, the links spelled with a name
/// only this machine uses are respelled first, through the ordinary write
/// path.
///
/// Skipped on a `--domain` run for the reason the orphan check is: the fix
/// respells links in every domain, which would act on domains the reader did
/// not name. Never an error: a check that could not be made says why.
async fn check_names(
    domain_filter: Option<&str>,
    fix: bool,
    config_override: Option<&Path>,
    db_override: Option<&Path>,
    db: &Path,
    backend: DatabaseBackend,
) -> Option<NamesDoctor> {
    if domain_filter.is_some() {
        return None;
    }
    let daemon_may_answer = crystalline_service::use_daemon(db_override, config_override)
        && instance::read_lock_info().is_some_and(|i| instance::process_alive(i.pid));
    if !orphan_check_has_a_route(
        daemon_may_answer,
        matches!(backend, DatabaseBackend::Turso),
        db.is_file(),
    ) {
        return None;
    }
    let report = match crystalline_service::name_report(fix, db_override, config_override).await {
        Ok(report) => report,
        Err(e) => {
            return Some(NamesDoctor {
                error: Some(format!("{e:#}")),
                ..NamesDoctor::default()
            });
        }
    };
    match serde_json::from_value::<NamesDoctor>(report) {
        Ok(names) => Some(names),
        Err(e) => Some(NamesDoctor {
            error: Some(format!("the name report did not parse: {e}")),
            ..NamesDoctor::default()
        }),
    }
}

/// Rows whose domain nobody registers any more, asked of the daemon that owns
/// the index and otherwise read from the index directly - the same
/// daemon-first shape the file stamps above take, with the difference that
/// this one *writes* when `fix` is set, and can, because the daemon that owns
/// the index does the writing.
///
/// The grace period an unattended sweep waits out is never applied here: a
/// person running `doctor` is the signal it waits for, so an index inherited
/// from a version that stranded its rows clears on the first `--fix` rather
/// than a week after it.
///
/// Never an error. A daemon that did not answer and an index that would not
/// open both leave the section out, and [`DoctorReport::index`] says why in
/// the run's own words.
async fn check_orphaned_rows(
    domain_filter: Option<&str>,
    fix: bool,
    config_override: Option<&Path>,
    db_override: Option<&Path>,
    db: &Path,
    backend: DatabaseBackend,
) -> Option<OrphanedRowsDoctor> {
    // A `--domain` run answers about the domain it names, and an unregistered
    // one can never be that: `select_domains` resolves registered names only.
    // Collecting here would act on domains the reader did not name.
    if domain_filter.is_some() {
        return None;
    }
    let daemon_may_answer = crystalline_service::use_daemon(db_override, config_override)
        && instance::read_lock_info().is_some_and(|i| instance::process_alive(i.pid));
    if !orphan_check_has_a_route(
        daemon_may_answer,
        matches!(backend, DatabaseBackend::Turso),
        db.is_file(),
    ) {
        return None;
    }
    let report =
        match crystalline_service::collect_orphaned_domains(!fix, db_override, config_override)
            .await
        {
            Ok(report) => report,
            // Said out loud rather than dropped. A daemon that refused the
            // request and an index that failed under it both land here, and
            // an absent section would be indistinguishable from a machine
            // with nothing to report.
            Err(e) => {
                return Some(OrphanedRowsDoctor {
                    error: Some(format!("{e:#}")),
                    ..OrphanedRowsDoctor::default()
                });
            }
        };
    let dry_run = report.get("dry_run").and_then(serde_json::Value::as_bool) != Some(false);
    let mut domains = Vec::new();
    for row in report
        .get("considered")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let kept = row.get("kept").and_then(serde_json::Value::as_str);
        let row_dropped = row.get("row_dropped").and_then(serde_json::Value::as_bool) == Some(true);
        let row_droppable = row
            .get("row_droppable")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        // A domain whose rows are already gone has nothing at stake, and is
        // reported only for its empty row: one `--fix` drops (or just
        // dropped) so the name is free again. A row nothing here may drop (a
        // journal that could not be read, a read-only instance) would be a
        // line that never goes away, so it is left out.
        if kept == Some("no_rows") && !row_dropped && !row_droppable {
            continue;
        }
        let collectable = row.get("collected").and_then(serde_json::Value::as_bool) == Some(true);
        domains.push(OrphanedDomainDoctor {
            name: row
                .get("domain")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            kind: row
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("file")
                .to_string(),
            engrams: row
                .get("engrams")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
            age_days: row.get("age_days").and_then(serde_json::Value::as_i64),
            collectable,
            // On a preview `collected` is what a real run would take; only a
            // run that was allowed to write actually took it.
            collected: collectable && !dry_run,
            kept: kept.map(str::to_string),
            row_dropped,
            row_droppable,
        });
    }
    Some(OrphanedRowsDoctor {
        domains,
        skipped: report
            .get("skipped")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        error: None,
    })
}

/// Whether the orphan check has any route to the index worth trying.
///
/// The file question is the narrow one it looks like: a Turso install that has
/// never synced has no index file, and the direct route would create an empty
/// one to discover that a machine with no knowledge in it has no orphaned
/// rows. It says nothing about the other two shapes. A daemon answers over its
/// socket whatever backend it serves, and a Postgres install keeps its index
/// in a server rather than in that file, so gating either on the file would
/// suppress the section on an install that has plenty to report.
fn orphan_check_has_a_route(daemon_may_answer: bool, file_backed: bool, db_exists: bool) -> bool {
    daemon_may_answer || !file_backed || db_exists
}

/// What a running daemon answered about one domain's file stamps.
enum DaemonStamps {
    /// No daemon answered this run, so the index is read directly or not at
    /// all.
    NotAsked,
    /// The stamps the daemon holds, none for a domain it never synced.
    Served(HashMap<String, FileStamp>),
    /// The daemon answered and does not know the domain.
    NotServed,
}

/// The per-domain file stamps a running daemon serves over its ctl socket,
/// keyed by domain name and then by domain-relative path, or `None` when no
/// daemon answered.
///
/// A daemon refuses a name it does not know. That is an answer about the
/// domain and no silence, so it is asked again without a name: an answer
/// without `domain` in it means the daemon does not serve it.
///
/// Never an error: a daemon that is not running, one that refuses the request
/// and one whose answer does not parse all mean the same thing to the caller,
/// which is that the direct open is the route to try next.
async fn daemon_file_stamps(
    domain: Option<&str>,
) -> Option<HashMap<String, HashMap<String, FileStamp>>> {
    let ask = |domain: Option<&str>| {
        crystalline_service::ctl_routed(
            serde_json::json!({ "v": 1, "cmd": "file_stamps", "domain": domain }),
        )
    };
    let data = match ask(domain).await {
        Err(_) if domain.is_some() => ask(None).await,
        answer => answer,
    }
    .ok()??;
    serde_json::from_value(data.get("domains")?.clone()).ok()
}

/// Why the index-backed checks did not run, written as guidance: what holds
/// the index, and the command that gets a full report. A person who runs
/// `doctor` while a daemon is up used to see nothing but the raw locking
/// error, which named neither.
fn index_unavailable_reason(
    location: &crystalline_service::instance::IndexLocation,
    error: &str,
    service: &ServiceDoctor,
    bypassed: bool,
) -> String {
    let at = location.at();
    let pid = service
        .lock_pid
        .map(|p| p.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let skipped = "so the orphan, unindexed, embedding and tag checks did not run";
    // Not a holder problem: see `instance::words_for_holder`.
    if crystalline_index::is_schema_too_new_text(error) {
        return format!("the index {at} cannot be used by this binary, {skipped}. {error}");
    }
    // The wedge first: it is the one holder `--fix` can do something about.
    if service.daemon_unresponsive && !service.daemon_dislodged {
        return format!(
            "an unresponsive daemon (pid {pid}) holds the index {at} and answers nothing on its socket, {skipped}. Rerun `crystalline doctor --fix` to replace it. The index reported: {error}"
        );
    }
    let live_daemon = instance::read_lock_info().is_some_and(|i| instance::process_alive(i.pid));
    if live_daemon && bypassed {
        return format!(
            "the running Crystalline daemon (pid {pid}) owns the index {at}, and --db or --config told doctor to read {} directly instead of asking the daemon, {skipped}. Run `crystalline doctor` without --db and --config to have the daemon answer them, or stop it first with `crystalline ctl shutdown`. The index reported: {error}",
            location.direct_target()
        );
    }
    if live_daemon {
        return format!(
            "the running Crystalline daemon (pid {pid}) owns the index {at} and did not answer doctor's request for its file stamps, {skipped}. Stop it with `crystalline ctl shutdown` and run `crystalline doctor` again. The index reported: {error}"
        );
    }
    match location {
        crystalline_service::instance::IndexLocation::File(_) => format!(
            "the index {at} could not be opened, {skipped}. Check that the file is readable and that no other process is holding it; `crystalline doctor --fix` clears a lock or socket file a killed daemon left behind. The index reported: {error}"
        ),
        crystalline_service::instance::IndexLocation::Database(_) => format!(
            "the index {at} could not be opened, {skipped}. {} The database reported: {error}",
            crystalline_service::instance::database_open_advice()
        ),
    }
}

fn select_domains(cfg: &GlobalConfig, only: Option<&str>) -> Result<Vec<(String, DomainEntry)>> {
    match only {
        Some(name) => {
            let entry = cfg
                .domains
                .get(name)
                .ok_or_else(|| anyhow!("no domain named '{name}' is registered"))?;
            Ok(vec![(name.to_string(), entry.clone())])
        }
        None => Ok(cfg
            .domains
            .iter()
            .map(|(n, e)| (n.clone(), e.clone()))
            .collect()),
    }
}

/// One domain's diagnostics. `daemon_stamps` carries the file stamps a
/// running daemon served for this domain, which is the index read whenever
/// the daemon holds the index file; `store` is the direct open, used when
/// there is no daemon to ask. At most one of the two is ever `Some`, and both
/// produce the identical orphan, unindexed and unsyncable sets - the split
/// between "not indexed yet" and "cannot be indexed until the frontmatter is
/// fixed" is computed here, off the stamps, whichever route delivered them.
async fn check_domain(
    name: &str,
    entry: &DomainEntry,
    store: Option<&dyn Store>,
    daemon_stamps: DaemonStamps,
    rebuild_marker: Option<(String, Option<String>)>,
    fix: bool,
    read_only: bool,
) -> Result<DomainDoctor> {
    // The marker is stamped onto every shape of report, not only the one the
    // on-disk checks run to the end of. A domain whose folder has gone is
    // exactly how a rebuild gets interrupted in the first place, and that
    // report must still say a rebuild did not finish rather than only that the
    // path is missing.
    let not_served = matches!(daemon_stamps, DaemonStamps::NotServed) && !entry.is_virtual();
    let stamps = match daemon_stamps {
        DaemonStamps::NotAsked => None,
        DaemonStamps::Served(stamps) => Some(stamps),
        // Empty, so a file that does not parse is still told apart from the
        // rest, which is taken out again below.
        DaemonStamps::NotServed => Some(HashMap::new()),
    };
    let mut d = check_domain_checks(name, entry, store, stamps, fix, read_only).await?;
    if not_served {
        // No file of it waits for a sync, and a sync through this daemon
        // would only be refused.
        d.unknown_to_daemon = true;
        d.index_checked = false;
        d.unindexed.clear();
    }
    if let Some((started, kind)) = rebuild_marker {
        d.rebuild_started = Some(started);
        d.rebuild_kind = kind;
    }
    Ok(d)
}

/// Every registry key the MANIFEST at `path` declares with a value the
/// registry does not list, read through the core parser so the finding says
/// exactly what the domain obeys. An unreadable or unparseable MANIFEST
/// yields nothing here: `manifest_present` and the E001 check own that.
fn policy_problems(path: &Path) -> Vec<PolicyProblem> {
    let Ok(source) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(engram) = crystalline_core::parse_engram(&source) else {
        return Vec::new();
    };
    let manifest = crystalline_core::Manifest::from_engram(&engram, &source);
    crystalline_core::policy_registry()
        .iter()
        .filter_map(|spec| {
            let (declared, effective) = manifest.policy(spec.key)?;
            let declared = declared?;
            (!spec.accepts(declared)).then(|| PolicyProblem {
                key: spec.key.to_string(),
                declared: declared.to_string(),
                read_as: effective.to_string(),
            })
        })
        .collect()
}

/// The values one registry key takes, or nothing for a key the registry does
/// not know - which no [`PolicyProblem`] ever carries, since the finding is
/// built from the registry itself.
fn policy_values(key: &str) -> &'static [&'static str] {
    crystalline_core::policy_registry()
        .iter()
        .find(|spec| spec.key == key)
        .map(|spec| spec.values)
        .unwrap_or(&[])
}

/// What a declared value has to become, as a sentence: the values a key
/// takes, or for a text key what that key holds.
fn policy_expected(key: &str) -> String {
    match policy_values(key) {
        [] if key == crystalline_core::REFLECTION_HOME_KEY
            || key == crystalline_core::EVOLVE_HOME_KEY =>
        {
            "an http or https address with no trailing slash".to_string()
        }
        [] if key == crystalline_core::TEAM_KEY => {
            crystalline_core::TeamForge::GitHub.as_str().to_string()
        }
        [] => "a valid domain name".to_string(),
        values => join_or(values),
    }
}

/// `a`, `a or b`, `a, b or c`: the values a key takes, read as a sentence
/// rather than as a list a reader has to parse.
fn join_or(values: &[&str]) -> String {
    match values {
        // Never reached: `policy_expected` answers a key with no values first.
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// What a domain reads a policy key as, for the printed line: the value
/// itself, or for a text key an invalid declaration leaves empty, what that
/// means for the key.
fn policy_read_as<'a>(key: &str, read_as: &'a str) -> &'a str {
    match (read_as.is_empty(), key) {
        (false, _) => read_as,
        (true, crystalline_core::REFLECTION_HOME_KEY) => "ignored; the Reflection has no home",
        (true, crystalline_core::EVOLVE_HOME_KEY) => {
            "ignored; every clone may run a scheduled evolve"
        }
        (true, crystalline_core::TEAM_KEY) => "ignored; not treated as a team domain",
        (true, _) => "ignored; the local name holds",
    }
}

/// [`check_domain`] without the rebuild marker: the path, MANIFEST, orphan,
/// unindexed and encoding checks themselves.
async fn check_domain_checks(
    name: &str,
    entry: &DomainEntry,
    store: Option<&dyn Store>,
    daemon_stamps: Option<HashMap<String, FileStamp>>,
    fix: bool,
    read_only: bool,
) -> Result<DomainDoctor> {
    // A virtual domain has no filesystem, so the on-disk checks (path, MANIFEST,
    // orphans, unindexed, encoding) do not apply. Report its database engram
    // count instead.
    if entry.is_virtual() {
        let mut d = DomainDoctor {
            name: name.to_string(),
            kind: "virtual".to_string(),
            path: "(virtual)".to_string(),
            is_virtual: true,
            path_exists: true,
            manifest_present: true,
            ..Default::default()
        };
        // The count needs the store itself, so a run served by the daemon
        // leaves it absent rather than reporting a fabricated zero.
        if let Some(store) = store {
            let count = store
                .list_engrams(name, None, None)
                .await
                .map(|e| e.len() as i64)
                .unwrap_or(0);
            d.engrams = Some(count);
            d.index_checked = true;
        }
        return Ok(d);
    }

    let path = cmd::resolve_domain_path(entry).unwrap_or_default();
    let path_exists = path.is_dir();
    let manifest_present = path_exists && path.join("MANIFEST.md").is_file();
    // Why `--fix` leaves this domain's files alone, if it does: the instance
    // is read-only, or the domain is. `None` lets `--fix` repair.
    let refusal: Option<String> = if read_only {
        Some(READ_ONLY_NOTE.to_string())
    } else if path_exists && crystalline_core::read_only_at(&path).is_on() {
        Some(crystalline_service::engine::read_only_sentence(name))
    } else {
        None
    };

    let mut d = DomainDoctor {
        name: name.to_string(),
        kind: "file".to_string(),
        path: path.display().to_string(),
        is_virtual: false,
        engrams: None,
        path_exists,
        manifest_present,
        ..Default::default()
    };

    if manifest_present {
        d.policy_problems = policy_problems(&path.join("MANIFEST.md"));
    }

    if !path_exists {
        return Ok(d);
    }

    // (c) Encoding problems and (b') unsyncable files: one verify_paths call
    // sources both. Encoding delegates to E006 rather than re-implementing
    // BOM/null-byte detection; E001 (frontmatter that fails to parse at all)
    // is kept keyed by its root-relative, forward-slashed path so it can be
    // matched against the unindexed set below - `verify` reports an absolute
    // path, the unindexed set does not, so they are normalised to the same
    // shape before comparing.
    let mut unsyncable_by_path: BTreeMap<String, String> = BTreeMap::new();
    let mut duplicate_paths: BTreeSet<String> = BTreeSet::new();
    let mut second_block_paths: BTreeSet<String> = BTreeSet::new();
    if let Ok(report) = verify::verify_paths([&path], &VerifyOptions::default()) {
        for issue in report.issues {
            match issue.rule {
                "E006" => {
                    d.encoding_issues.push(EncodingIssue {
                        path: issue.path.display().to_string(),
                        line: issue.line,
                        message: issue.message,
                    });
                }
                "E001" => {
                    unsyncable_by_path
                        .insert(relative_slash_path(&path, &issue.path), issue.message);
                }
                "E010" => {
                    duplicate_paths.insert(relative_slash_path(&path, &issue.path));
                }
                "E012" => {
                    second_block_paths.insert(relative_slash_path(&path, &issue.path));
                }
                _ => {}
            }
        }
    }

    // (l) A frontmatter key held more than once (E010): one entry per file,
    // and with --fix one copy is kept when all copies agree. In a team
    // domain the copy the base snapshot has is the one kept, so a file
    // whose only local change was the extra copy stops being a change.
    let base_dir = entry
        .origin
        .as_ref()
        .and_then(|_| config::origin_state_dir(name).ok());
    for rel in duplicate_paths {
        let file = path.join(&rel);
        let Ok(source) = std::fs::read_to_string(&file) else {
            continue;
        };
        let keys = crystalline_core::frontmatter::duplicate_keys(&source);
        if keys.is_empty() {
            continue;
        }
        let base = base_dir
            .as_deref()
            .and_then(|dir| read_base_file(dir, &rel).ok().flatten())
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let mut plan = plan_duplicate_fix(&source, base.as_deref(), entry.is_overlay());
        // A read-only instance or domain never has a file written, doctor
        // included.
        if let Some(note) = &refusal
            && plan.is_ok()
        {
            plan = Err(note.clone());
        }
        let mut report = DuplicateKeyFile {
            path: rel,
            keys,
            fixable: plan.is_ok(),
            fixed: false,
            not_fixed: plan.as_ref().err().cloned(),
        };
        if fix && let Ok(text) = plan {
            match write_fix(&file, &source, &text) {
                Ok(()) => report.fixed = true,
                Err(note) => report.not_fixed = Some(note),
            }
        }
        d.duplicate_keys.push(report);
    }

    // (n) 0.33.0's second frontmatter blocks (E012): with --fix the block
    // is merged into the engram's own, by the rules a write lifts a block in
    // its content by. A reviewing domain's folder only moves through a
    // merge, so there the file is left for a rewrite through a write.
    for rel in second_block_paths {
        let file = path.join(&rel);
        let Ok(source) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Some(block) = crystalline_core::frontmatter::second_block(&source) else {
            continue;
        };
        let mut plan = match crystalline_core::frontmatter::merge_second_blocks(&source) {
            Some(crystalline_core::frontmatter::BlockMerge::Merged(text)) => Ok(text),
            Some(crystalline_core::frontmatter::BlockMerge::NotRepairable(why)) => Err(format!(
                "--fix leaves it: {why}. Rewrite the engram with write_engram and overwrite: true"
            )),
            None => continue,
        };
        if let Some(note) = &refusal
            && plan.is_ok()
        {
            plan = Err(note.clone());
        }
        if entry.is_overlay() && plan.is_ok() {
            plan = Err(REVIEWED_NOTE.to_string());
        }
        let mut report = SecondBlockFile {
            path: rel,
            line: block.line,
            keys: block.keys,
            fixable: plan.is_ok(),
            fixed: false,
            not_fixed: plan.as_ref().err().cloned(),
        };
        if fix && let Ok(text) = plan {
            match write_fix(&file, &source, &text) {
                Ok(()) => report.fixed = true,
                Err(note) => report.not_fixed = Some(note),
            }
        }
        d.second_blocks.push(report);
    }

    // (m) 0.20.0's stray second copies. In every domain, team domains
    // included: a fix is an ordinary local change the next share carries.
    let mut stray_files: HashSet<String> = HashSet::new();
    for pair in stray_pairs(&path) {
        let report = settle_stray(&path, &pair, entry.is_overlay(), refusal.as_deref(), fix);
        // Only a pair still on disk is its own finding. After a fix the
        // engram's file may not be indexed yet (the copy was the indexed
        // one), and then `unindexed` says so and sends the person to sync.
        if !report.fixed {
            stray_files.insert(pair.stray.rel.clone());
            stray_files.insert(pair.original.rel.clone());
        }
        d.stray_copies.push(report);
    }
    let blocked: HashSet<String> = d
        .duplicate_keys
        .iter()
        .filter(|f| !f.fixed)
        .map(|f| f.path.clone())
        .collect();

    // (a) + (b): DB orphans and unindexed files, from whichever route reached
    // the index. `domain_id` stays `None` on the daemon-served route, which is
    // what keeps `--fix` from pretending it can delete rows through it.
    let mut domain_id = None;
    let stamps = match daemon_stamps {
        Some(stamps) => Some(stamps),
        None => match store {
            Some(store) => {
                let id = store
                    .upsert_domain(
                        name,
                        Some(&path.to_string_lossy()),
                        crystalline_index::DomainKind::File,
                    )
                    .await
                    .map_err(|e| anyhow!("could not read domain '{name}': {e}"))?;
                domain_id = Some(id);
                Some(
                    store
                        .file_stamps(id)
                        .await
                        .map_err(|e| anyhow!("could not read file stamps for '{name}': {e}"))?,
                )
            }
            None => None,
        },
    };
    if let Some(stamps) = stamps {
        d.index_checked = true;
        // The mode in effect, from the stamps just read: an engram still
        // waiting under a pending switch is an engram, and a page of an
        // effective Reflection never is.
        let reflection = crystalline_index::reflection_mode(&path, stamps.keys());
        let on_disk = markdown_rel_paths(&path, &DomainLayout::at(&path, reflection));
        let disk_set: HashSet<&str> = on_disk.iter().map(String::as_str).collect();
        let db_set: HashSet<&str> = stamps.keys().map(String::as_str).collect();

        let mut orphans: Vec<String> = stamps
            .keys()
            .filter(|p| !disk_set.contains(p.as_str()))
            .cloned()
            .collect();
        orphans.sort();
        let mut unindexed: Vec<String> = on_disk
            .into_iter()
            .filter(|p| !db_set.contains(p.as_str()))
            .collect();
        unindexed.sort();

        // A path with an E001 finding is not merely unsynced, it cannot be
        // indexed at all until its frontmatter is fixed - split it out.
        let mut unsyncable: Vec<UnsyncableFile> = Vec::new();
        unindexed.retain(|p| {
            // Both files of a stray pair are their own finding, above.
            if stray_files.contains(p) {
                return false;
            }
            // A repeated frontmatter key is its own finding, above.
            if blocked.contains(p) {
                return false;
            }
            match unsyncable_by_path.remove(p) {
                Some(message) => {
                    unsyncable.push(UnsyncableFile {
                        path: p.clone(),
                        message,
                    });
                    false
                }
                None => true,
            }
        });
        d.unsyncable = unsyncable;

        // Only the direct route can delete. Over a daemon the orphans are
        // still reported, with the render saying plainly what removing them
        // takes, rather than being silently left in place.
        if let (true, Some(store), Some(domain_id)) = (fix, store, domain_id)
            && !orphans.is_empty()
        {
            // One transaction for the whole removal: each row, its children
            // and the unbinding of every reference that named it land
            // together or not at all.
            let tx = store.begin().await?;
            let removed = async {
                for p in &orphans {
                    store.delete_engram(domain_id, p).await?;
                }
                Ok::<usize, crystalline_index::IndexError>(orphans.len())
            }
            .await;
            match removed {
                Ok(n) => {
                    tx.commit().await?;
                    d.orphans_removed += n;
                }
                Err(e) => {
                    let _ = tx.rollback().await;
                    return Err(e.into());
                }
            }
        }
        d.orphans = orphans;
        d.unindexed = unindexed;

        // Ownership: who hosts this file domain in a shared database. Unhosted
        // (single-instance) domains leave this `None`.
        if let (Some(store), Some(domain_id)) = (store, domain_id)
            && let Ok(Some(host)) = store.domain_host(domain_id).await
        {
            d.host_instance_id = Some(host.instance_id);
            d.host_label = Some(host.label);
            d.host_heartbeat_at = Some(host.heartbeat_at);
        }
    }

    Ok(d)
}

/// Write `text` over `file` for `--fix`: into a sibling temporary file, then
/// renamed into place, so a crash or a full disk never leaves the engram cut
/// short. Right before the rename the file is read again, and if it no longer
/// holds `source` (an agent or a person wrote it meanwhile) the fix is
/// dropped and the newer text stays. The error is the note the report shows.
fn write_fix(file: &Path, source: &str, text: &str) -> Result<(), String> {
    let tmp = fix_temp_path(file);
    // Every domain file is stored as LF, whatever the text it came from held.
    let text = crystalline_core::to_lf(text);
    let written = std::fs::write(&tmp, text.as_bytes()).and_then(|()| {
        let permissions = std::fs::metadata(file)?.permissions();
        std::fs::set_permissions(&tmp, permissions)
    });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Writing the file failed: {e}"));
    }
    if std::fs::read_to_string(file).ok().as_deref() != Some(source) {
        let _ = std::fs::remove_file(&tmp);
        return Err(CHANGED_NOTE.to_string());
    }
    std::fs::rename(&tmp, file).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Writing the file failed: {e}")
    })
}

/// The temporary file [`write_fix`] writes first: a hidden sibling
/// (`.<name>.doctor-fix.<pid>.<seq>`), so neither a sync nor remote change
/// detection, which walk every file that is not hidden, ever picks up one a
/// crash left behind.
fn fix_temp_path(file: &Path) -> std::path::PathBuf {
    crystalline_core::path::hidden_temp_path(file, "doctor-fix")
}

/// What `--fix` would write for a file with repeated keys, or why it leaves
/// the file. A reviewing domain's folder only moves through a merge, so there
/// the fix only counts when it restores the base snapshot byte for byte.
fn plan_duplicate_fix(source: &str, base: Option<&str>, reviewing: bool) -> Result<String, String> {
    use crystalline_core::frontmatter::{Collapse, collapse_duplicate_keys};
    match collapse_duplicate_keys(source, base) {
        Collapse::Collapsed(text) if reviewing && base != Some(text.as_str()) => {
            Err(REVIEWED_NOTE.to_string())
        }
        Collapse::Collapsed(text) => Ok(text),
        Collapse::ValuesDiffer(_) => Err(
            "Another key in this file has different values, so --fix leaves the file".to_string(),
        ),
        Collapse::Unchanged | Collapse::NotRepairable => Err(
            "The file still does not parse without the extra copies, so --fix leaves it"
                .to_string(),
        ),
    }
}

/// One file of a stray pair: where it is and what it holds.
#[derive(Debug, Clone)]
struct StrayFile {
    rel: String,
    source: String,
    /// The file's modification time, when it was the same right before and
    /// right after `source` was read.
    modified: Option<std::time::SystemTime>,
    /// The title in the file's frontmatter.
    title: String,
}

/// A stray copy and the engram's own file, answering to one permalink.
#[derive(Debug, Clone)]
struct StrayPair {
    permalink: String,
    /// Whether both titles slugify to the copy's file name.
    from_overwrite: bool,
    stray: StrayFile,
    original: StrayFile,
}

/// Every pair of parsed markdown files in one folder that answer to one
/// permalink, where exactly one of the two is named after the permalink's
/// last segment: that one is the copy 0.20.0's overwrite wrote at the slug
/// path of the title, the other the engram's own file. Only the file name is
/// compared, since the overwrite kept the folder as the disk spells it and
/// the permalink slugifies it. Neither side's index state is assumed.
fn stray_pairs(root: &Path) -> Vec<StrayPair> {
    let mut by_key: BTreeMap<(String, String), Vec<StrayFile>> = BTreeMap::new();
    // The mode in effect, as a share takes it. No index has been read yet,
    // so it is asked of the files on disk: while a switch is pending, the
    // engrams still under `reflections/` are engrams here too.
    let layout = DomainLayout::at(
        root,
        crystalline_index::reflection_mode(root, std::iter::empty::<&str>()),
    );
    for rel in markdown_rel_paths(root, &layout) {
        let file = root.join(&rel);
        // The time is read before and after the text. A write in between
        // would pair one text with the other's time, so then the time counts
        // as unknown, and an unknown time never lets the fix run.
        let mtime = || std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        let before = mtime();
        let Ok(source) = std::fs::read_to_string(&file) else {
            continue;
        };
        let modified = before.filter(|&before| mtime() == Some(before));
        let Ok(engram) = crystalline_core::parse_engram(&source) else {
            continue;
        };
        // The permalink the index gives the file.
        let permalink = engram
            .frontmatter
            .permalink
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| crystalline_core::slugify(&rel));
        let folder = rel
            .rsplit_once('/')
            .map(|(folder, _)| folder.to_string())
            .unwrap_or_default();
        by_key
            .entry((folder, permalink))
            .or_default()
            .push(StrayFile {
                rel,
                source,
                modified,
                title: engram.frontmatter.title.clone(),
            });
    }
    let mut pairs = Vec::new();
    for ((_, permalink), files) in by_key {
        let [a, b] = files.as_slice() else {
            continue;
        };
        let last = permalink.rsplit('/').next().unwrap_or(&permalink);
        let stray_name = format!("{last}.md");
        let named = |file: &StrayFile| file.rel.rsplit('/').next() == Some(stray_name.as_str());
        let (stray, original) = match (named(a), named(b)) {
            (true, false) => (a.clone(), b.clone()),
            (false, true) => (b.clone(), a.clone()),
            _ => continue,
        };
        // 0.20.0 wrote the copy at the slug of the title and found the
        // original through that same title, so both titles lead to the
        // copy's file name. Two files that only share a permalink do not.
        let from_overwrite = [&stray, &original]
            .iter()
            .all(|file| crystalline_core::slugify(&file.title) == last);
        pairs.push(StrayPair {
            permalink,
            from_overwrite,
            stray,
            original,
        });
    }
    pairs
}

/// Whether two engrams hold the same text apart from `generated`: the
/// frontmatter compared as parsed, the body byte for byte.
fn same_apart_from_generated(a: &str, b: &str) -> bool {
    let (Ok(mut a), Ok(mut b)) = (
        crystalline_core::parse_engram(a),
        crystalline_core::parse_engram(b),
    ) else {
        return false;
    };
    a.frontmatter.generated = None;
    b.frontmatter.generated = None;
    a.frontmatter == b.frontmatter && a.body == b.body
}

/// When a file was written: its `generated.at`, else its `recorded_at`, else
/// the file's modification time.
fn written_at(file: &StrayFile) -> Option<time::Stamp> {
    let engram = crystalline_core::parse_engram(&file.source).ok();
    let frontmatter = engram.as_ref().map(|e| &e.frontmatter);
    if let Some(at) = frontmatter
        .and_then(|f| f.generated.as_ref())
        .and_then(|g| g.at)
    {
        return Some(at.stamp());
    }
    if let Some(day) = frontmatter.and_then(|f| f.recorded_at) {
        return day.start_utc();
    }
    file.modified.and_then(time::Stamp::from_system_time)
}

/// What doctor reports about one stray pair, and what `--fix` did about it,
/// in the order the spec rules: a reviewing domain and a read-only instance
/// or domain are left, an identical copy is deleted, a newer copy's text moves into the
/// original and the copy goes, and a copy the original changed after is left.
fn settle_stray(
    root: &Path,
    pair: &StrayPair,
    reviewing: bool,
    refusal: Option<&str>,
    fix: bool,
) -> StrayCopy {
    let stray_abs = root.join(&pair.stray.rel);
    let original_abs = root.join(&pair.original.rel);
    let same_text = same_apart_from_generated(&pair.stray.source, &pair.original.source);
    // Each side is stamped on its own, so a file with `generated.at` can meet
    // one with only `recorded_at`, read as that day's midnight UTC: an exact
    // time against a date, which can call either side newer within that day.
    let stamped_newer = match (written_at(&pair.stray), written_at(&pair.original)) {
        (Some(stray), Some(original)) => stray > original,
        _ => false,
    };
    // A hand edit of the original in an editor leaves its `generated.at` as
    // it was, so the stamps alone would let the copy's older text overwrite
    // it. The original's file must also not have been modified after the
    // copy's. A pull that rewrote the times makes this too careful, never
    // careless: doctor then only reports and the person decides.
    let original_touched_after = match (pair.original.modified, pair.stray.modified) {
        (Some(original), Some(stray)) => original > stray,
        _ => true,
    };
    let newer = stamped_newer && !original_touched_after;
    let mut report = StrayCopy {
        path: pair.stray.rel.clone(),
        original: pair.original.rel.clone(),
        permalink: pair.permalink.clone(),
        from_overwrite: pair.from_overwrite,
        same_text,
        newer,
        fixable: false,
        fixed: false,
        note: None,
    };
    // Not a copy from 0.20.0: reported, never adopted or deleted.
    if !pair.from_overwrite {
        return report;
    }
    if reviewing {
        report.note = Some(REVIEWED_NOTE.to_string());
        return report;
    }
    if let Some(note) = refusal {
        report.note = Some(note.to_string());
        return report;
    }
    report.fixable = same_text || newer;
    if !fix || !report.fixable {
        return report;
    }
    if !same_text {
        // The adopt: the copy's bytes over the original, through the hidden
        // temp and the re-read that drops the fix when the original changed.
        if let Err(note) = write_fix(&original_abs, &pair.original.source, &pair.stray.source) {
            report.note = Some(note);
            return report;
        }
    }
    // The copy is read again right before it goes: while it is the indexed
    // file, a write by title lands on it, and that text must not be lost.
    // After an adopt the next run then finds the pair again and compares.
    if std::fs::read_to_string(&stray_abs).ok().as_deref() != Some(pair.stray.source.as_str()) {
        report.note = Some(if same_text {
            CHANGED_NOTE.to_string()
        } else {
            format!(
                "{} now has the text of the copy. The copy changed while doctor ran, so --fix kept it: run doctor again",
                pair.original.rel
            )
        });
        return report;
    }
    match std::fs::remove_file(&stray_abs) {
        Ok(()) => report.fixed = true,
        // After an adopt the next run finds an identical pair and deletes it.
        Err(e) => report.note = Some(format!("Deleting the copy failed: {e}")),
    }
    report
}

/// Every `.md` file under `root`, relative and forward-slashed, skipping
/// dot-directories, dot-files, the OKF reserved filenames, the artifact
/// folders the MANIFEST provisions from inside the root and the Reflection's
/// folder while `layout` has it in effect. Mirrors the sync engine's own walk
/// so orphan and unindexed detection line up with what a sync would compute.
/// The caller builds `layout` with the Reflection mode it can know: the mode
/// in effect where it has read the index, the declared switch where not.
fn markdown_rel_paths(root: &Path, layout: &DomainLayout) -> Vec<String> {
    let mut out = Vec::new();
    // The prune the sync and verify apply: hidden folders, artifact folders
    // and an effective Reflection's folder are never entered.
    let walker = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !layout.prunes_dir(&slash_rel(root, e.path())));
    for entry in walker.filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = relative_slash_path(root, entry.path());
        // The OKF reserved names are never indexed (the sync walk skips them),
        // so counting them would report every generated index file as
        // unindexed. Markdown under assets/ is an attachment, never an
        // engram, so it is left out too.
        match layout.classify(&rel) {
            PathClass::Engram => out.push(rel),
            PathClass::Artifact
            | PathClass::EngramAsset
            | PathClass::Reserved
            | PathClass::Hidden
            | PathClass::Other
            | PathClass::Reflection(_) => {}
        }
    }
    out
}

/// `p`, relative to `root` and forward-slashed, matching the shape the sync
/// engine's own walk produces (and, in turn, what the unindexed and orphan
/// sets are keyed by). `verify::Issue::path` is constructed from the same
/// root but stays a platform `PathBuf`, so any comparison against those sets
/// goes through this first.
///
/// The fast path is a literal component-prefix strip: free, and exact for
/// every caller that built `p` by walking `root` itself (`markdown_rel_paths`
/// below, always). It can still fail for a path that names the same file but
/// was produced by a second, independent walk of "the same" root -
/// `check_domain` passes its own `path` into `verify::verify_paths` by
/// reference, but a config-round-tripped or Windows-verbatim-prefixed
/// (`\\?\C:\...`) form can disagree with a plain one even when both resolve
/// to the identical file (seen on Windows CI: a duplicate-key E001 finding
/// fell back into `unindexed` instead of `unsyncable`, because keeping the
/// unstripped absolute path on a failed strip can never equal a relative
/// entry, so the mismatch produced a wrong bucket with nothing on screen to
/// say so). Canonicalizing both sides and retrying converges them regardless
/// of which one carries the mismatched form - `dunce::canonicalize`
/// specifically, not `std::fs::canonicalize`, because it strips a Windows
/// verbatim prefix from its result rather than risking adding one, so two
/// paths naming the same file end up in the same shape either way. If even
/// that fails (one side no longer exists, a permission error), the file's
/// own name is returned - still relative, in the shape callers expect,
/// rather than the absolute string a silent mismatch used to produce. That
/// last fallback is the one answer this function cannot vouch for: a bare
/// name does not equal a nested key, and two files of the same name in
/// different folders collapse onto one. Both would land a finding in the
/// wrong bucket exactly as the original bug did, so the fallback logs a
/// warning and the next double fault leaves a trail instead of nothing.
fn relative_slash_path(root: &Path, p: &Path) -> String {
    if let Some(rel) = strip_to_slash(root, p) {
        return rel;
    }
    if let (Ok(canon_root), Ok(canon_p)) = (dunce::canonicalize(root), dunce::canonicalize(p))
        && let Some(rel) = strip_to_slash(&canon_root, &canon_p)
    {
        return rel;
    }
    // The double fault: neither the literal strip nor the canonicalized retry
    // could relate the two. A bare file name is the best answer left, and it
    // may not match the key the caller compares it against, so the fallback
    // says so rather than repeating the silence this helper exists to end.
    tracing::warn!(
        root = %root.display(),
        path = %p.display(),
        "could not relate a path to its domain root, falling back to its file name"
    );
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The literal, zero-cost half of [`relative_slash_path`]: `Some` only when
/// `root` is exactly a component prefix of `p`.
fn strip_to_slash(root: &Path, p: &Path) -> Option<String> {
    p.starts_with(root).then(|| slash_rel(root, p))
}

/// The report's words for who a stale lock used to belong to. A `lock_stale`
/// verdict now requires the OS lock to probe free (see [`ServiceDoctor::lock_stale`]),
/// so a genuinely stale lock can still carry no readable record at all - a
/// killed daemon that never got as far as `service.json`, or a legacy record
/// this reader could not parse - and "dead pid None" said nothing a person
/// could act on. "no record" says exactly what is known: not who it was, only
/// that nothing living claims it now.
fn stale_lock_holder_desc(pid: Option<u32>) -> String {
    match pid {
        Some(pid) => format!("dead pid {pid}"),
        None => "no record".to_string(),
    }
}

async fn check_service(
    fix: bool,
    client: Option<&crystalline_service::shaping::ClientView>,
) -> Result<ServiceDoctor> {
    // The record's primary home is `service.json`; a still-present pre-split
    // daemon's record sitting in the lock file itself counts as present too
    // (see `instance::read_lock_info`'s legacy fallback), so an upgraded
    // doctor still flags and cleans up an old-format leftover.
    let info_path = config::service_info_path()
        .map_err(|e| anyhow!("could not resolve the service record path: {e}"))?;
    let legacy_path = config::service_lock_path()
        .map_err(|e| anyhow!("could not resolve the service lock path: {e}"))?;
    let sock_path = config::service_sock_path()
        .map_err(|e| anyhow!("could not resolve the service socket path: {e}"))?;

    let lock_present = info_path.is_file() || legacy_path.is_file();
    let info = instance::read_lock_info();
    let pid = info.as_ref().map(|i| i.pid);
    let alive = info
        .as_ref()
        .is_some_and(|i| instance::process_alive(i.pid));
    // `!alive` alone is not enough: a lock file with no record, or a record
    // naming a dead pid, both read `alive = false` even when something else
    // entirely still holds the OS lock (the 2026-09-23 incident - a daemon
    // that had dropped its record but not yet exited kept the file locked
    // for minutes). A genuinely stale lock is also a *free* one, so the
    // real-lock probe is required alongside the record check; a lock that is
    // still held with no readable record falls to `holder_unknown` instead,
    // which never deletes anything.
    let lock_stale = lock_present && !alive && instance::service_lock_is_free();

    let socket_present = sock_path.exists();
    // The same guard as `lock_stale`: a socket beside a lock somebody holds
    // belongs to that holder, record or not, and deleting it would cut a
    // running daemon off from every client that has not connected yet.
    let socket_orphaned =
        socket_present && !(lock_present && alive) && instance::service_lock_is_free();

    // Who actually holds the lock, probed read-only: this is the check that
    // sees the wedge (a live daemon holding the lock while its socket answers
    // nothing), which every field above reads as a perfectly healthy service.
    let holder = instance::diagnose_holder().await;
    let daemon_unresponsive = matches!(holder, instance::HolderState::Unresponsive { .. });
    let holder_unknown = match &holder {
        instance::HolderState::Unknown { detail } => {
            Some(instance::unknown_holder_error(detail).to_string())
        }
        _ => None,
    };
    // Asked over the pipe whatever the record says, since a record can be
    // stale or private: a daemon that answers there is the one to describe.
    // When nothing listens, a live record still describes a daemon that has
    // lost its pipe, and its working directory, job and package identity do
    // not change while it runs.
    let facts = instance::ask_holder().await;
    let config_mismatch = match (&facts, client) {
        (Some(facts), Some(client)) => {
            crystalline_service::shaping::config_mismatches(facts, client)
        }
        _ => Vec::new(),
    };
    let runs_in = match facts {
        Some(facts) => facts.runs_in,
        None if alive => info.as_ref().and_then(|i| i.runs_in.clone()),
        None => None,
    };

    let mut s = ServiceDoctor {
        lock_present,
        lock_pid: pid,
        lock_stale,
        lock_removed: false,
        socket_present,
        socket_orphaned,
        socket_removed: false,
        daemon_unresponsive,
        daemon_dislodged: false,
        holder_unknown,
        runs_in,
        config_mismatch,
        auth_mcp: None,
    };

    if fix {
        // The wedge goes first: dislodging it releases the lock and removes
        // the record and socket file the checks below would otherwise trip
        // over. This is the same bounded, identity-verified dislodge a
        // connecting client performs, refusals included.
        if s.daemon_unresponsive {
            match instance::dislodge_unresponsive().await {
                Ok(instance::DislodgeOutcome::Dislodged { .. }) => s.mark_dislodged(),
                // The holder recovered between the diagnosis and the fix;
                // nothing to dislodge and nothing to report as unresolved.
                Ok(instance::DislodgeOutcome::NotNeeded) => s.daemon_unresponsive = false,
                Err(e) => s.holder_unknown = Some(e.to_string()),
            }
        }
        // One hold of the service lock across every removal below, not a
        // probe before each: the diagnosis above can take up to
        // `HOLDER_PROBE_TIMEOUT`, and a daemon that started in that window,
        // or starts while this deletes, would otherwise have its fresh record
        // and its lock file deleted under it (the 2026-09-23 incident's
        // shape). Held, a starting daemon waits in its own retry loop. A lock
        // that is held now is reported as recovered rather than removed, the
        // same treatment `daemon_unresponsive`'s `NotNeeded` case gets above.
        if s.lock_stale || s.socket_orphaned {
            remove_stale_service_files(
                &mut s,
                instance::hold_service_lock(),
                &info_path,
                &sock_path,
            );
        }
    }
    Ok(s)
}

/// The removals `--fix` makes for a stale lock and an orphaned socket,
/// under `hold`, the service lock taken without waiting. `None` means
/// something took the lock after the diagnosis, a daemon that started
/// meanwhile: nothing is removed, and both findings read as recovered.
fn remove_stale_service_files(
    s: &mut ServiceDoctor,
    hold: Option<instance::ServiceLockHold>,
    info_path: &Path,
    sock_path: &Path,
) {
    match hold {
        Some(hold) => {
            let info_removed = s.lock_stale && std::fs::remove_file(info_path).is_ok();
            if s.socket_orphaned {
                s.socket_removed = std::fs::remove_file(sock_path).is_ok();
            }
            // Last, while still held. A free service.lock with no daemon is
            // itself a leftover, and when only the socket was the finding,
            // the hold created this file.
            let lock_file_removed = hold.release_removing_file();
            if s.lock_stale {
                s.lock_removed = info_removed || lock_file_removed;
            }
        }
        None => {
            s.lock_stale = false;
            s.socket_orphaned = false;
        }
    }
}

/// Which `CRYSTALLINE_*` environment variables are active, straight off the
/// parsed overlay. `None` when the overlay is empty, the same "omit the
/// section rather than show it empty" rule [`check_github`] follows. Purely
/// informational: nothing here ever feeds `remaining_problems`.
fn check_environment(overlay: &EnvOverlay) -> Option<EnvironmentDoctor> {
    if overlay.is_empty() {
        return None;
    }

    let overrides = overlay
        .active_overrides()
        .into_iter()
        .filter(|(_, key, _)| !key.starts_with("domain.") && key != "github.token")
        .map(|(var, key, value)| EnvOverride { var, key, value })
        .collect();

    let domains = overlay
        .env_domains()
        .map(|(name, env_domain)| EnvDomainReport {
            var: env_domain.var.clone(),
            name: name.clone(),
            path: env_domain
                .entry
                .file_path()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            origin: env_domain.entry.origin.as_ref().map(render_origin),
        })
        .collect();

    Some(EnvironmentDoctor {
        config_path_var: overlay.config_path().map(|p| p.display().to_string()),
        overrides,
        domains,
        github_token: overlay.github_token().is_some(),
    })
}

/// Renders an [`OriginConfig`] as `owner/repo[/subpath]@branch`, the same
/// grammar `CRYSTALLINE_DOMAIN_<NAME>_ORIGIN` parses, so the report reads as
/// something an operator could paste back into that variable.
fn render_origin(origin: &OriginConfig) -> String {
    let mut s = origin.repo.clone();
    if let Some(path) = &origin.path {
        s.push('/');
        s.push_str(path);
    }
    s.push('@');
    s.push_str(origin.branch());
    s
}

/// Filesystem-only diagnostics for each coding harness `crystalline
/// install` wires up (every [`HarnessKind::ALL`] entry, a profile harness
/// only when it leaves a trace): whether a settings/hooks file exists,
/// whether it parses, whether it carries our managed hooks, the state of the
/// MCP entry and pointer file where the profile has them, and how many of
/// the six managed skills are present (a folder several harnesses write is
/// attributed to the rows that write it, a covered row shows its cover). No
/// shell-out to any harness CLI, so this stays fast and works offline; user
/// scope only, reusing `install`'s own presence predicate and skill list
/// rather than duplicating either. `None` when no harness leaves any trace
/// at all, the same "omit the section rather than show it empty" rule
/// [`check_environment`] and [`check_github`] follow.
///
/// The install receipt is loaded once here rather than inside
/// [`check_one_harness`], since every harness's user-scope entry lives in
/// the same file: a missing or corrupt receipt reads as the empty one
/// (nothing recorded), exactly like `install` itself treats it as disposable
/// derived state.
fn check_harnesses(cfg: &GlobalConfig) -> Option<Vec<HarnessDoctor>> {
    let book = receipt::receipt_path()
        .ok()
        .and_then(|p| receipt::load(&p).ok())
        .unwrap_or_default();
    // The provisioned skill files each harness still holds, for the files
    // a harness on MCP has left on disk.
    let provisioned = provision::receipt_path()
        .ok()
        .and_then(|p| provision::load(&p).ok())
        .unwrap_or_default();
    let roots = crystalline_core::HarnessRoots::of_user();
    let folders = skills_placement::Folders { roots: &roots };
    let mut harnesses: Vec<HarnessDoctor> = HarnessKind::ALL
        .into_iter()
        .map(|kind| {
            let mut doctor = check_one_harness(kind, &book);
            add_skill_delivery(&mut doctor, kind, &book, cfg, &provisioned, &folders);
            doctor
        })
        .collect();
    // Cursor also runs Claude Code's hooks, and the routing hook stays
    // silent there. Doctor cannot read Cursor's import setting (it lives in
    // the UI), so the note states the design and claims no state.
    let claude_hooked = harnesses
        .iter()
        .any(|h| h.name == HarnessKind::ClaudeCode.id() && h.session_start_hook);
    for h in &mut harnesses {
        if claude_hooked && h.name == HarnessKind::Cursor.id() && h.session_start_hook {
            h.note = Some(
                "The Claude Code routing hook also runs inside Cursor and stays silent there."
                    .to_string(),
            );
        }
    }
    // Decision 16: the legacy three are always listed once any harness
    // leaves a trace; a profile harness is listed only when something of
    // ours is on disk for it, so a machine without them reads as before.
    let any_trace = harnesses.iter().any(harness_has_trace);
    harnesses.retain(|h| {
        HarnessKind::from_id(&h.name).is_some_and(|k| k.profile().is_legacy())
            || harness_has_trace(h)
    });
    any_trace.then_some(harnesses)
}

/// Fill in how `kind` gets its skills from its user-scope row in `book`:
/// the delivery and its recorded reason, the last skill list request, the
/// override in `cfg` and the skill files a harness on MCP has left on disk.
/// A harness without a row gets only the override.
fn add_skill_delivery(
    doctor: &mut HarnessDoctor,
    kind: HarnessKind,
    book: &receipt::Receipt,
    cfg: &GlobalConfig,
    provisioned: &provision::ProvisionReceipt,
    folders: &skills_placement::Folders<'_>,
) {
    let ovr = cfg.skill_delivery_override(kind);
    doctor.skills_override = ovr.as_str().to_string();
    let Some(row) = book.find(kind.id(), "user", None) else {
        return;
    };
    let delivery = row.skills_delivery.unwrap_or(SkillDelivery::Files);
    doctor.skills_delivery = Some(delivery.as_str().to_string());
    doctor.skills_delivery_why = Some(
        row.skills_delivery_why
            .clone()
            .unwrap_or_else(|| why::WHY_NO_EVIDENCE.to_string()),
    );
    doctor.skills_list_seen_at = row.skills_list_seen_at.map(|at| at.rfc3339_secs_z());
    doctor.skills_list_seen_shown = row.skills_list_seen_at.map(|at| at.ymd_hm_utc());
    // A guard decides before the override (`session_decision`), so while
    // one holds the override changes nothing. Only a session hook records a
    // decision, so a harness without one never changes either.
    let guarded = has_no_session_hook(kind.id())
        || cfg.skills_serve() == config::SkillsServe::Never
        || !row.parts.mcp;
    let recorded = row.skills_delivery_why.as_deref();
    doctor.skills_override_pending = !guarded
        && match ovr {
            SkillDeliveryOverride::Off => recorded != Some(why::WHY_OVERRIDE_OFF),
            SkillDeliveryOverride::On => recorded != Some(why::WHY_OVERRIDE_ON),
            SkillDeliveryOverride::Auto => {
                matches!(recorded, Some(why::WHY_OVERRIDE_OFF | why::WHY_OVERRIDE_ON))
            }
        };
    if delivery == SkillDelivery::Mcp {
        // The managed set is withdrawn, so nothing is "not installed yet".
        doctor.skills_pending.clear();
        doctor.skills_left_over = skills_left_over(kind, row, book, provisioned, folders);
    }
}

/// The skill files a harness on MCP still has on disk and the next session
/// start that may remove files withdraws: the built-in ones the session
/// step names ([`crate::skill_delivery::withdrawable_skills`], the same
/// check, so the two agree), plus the provisioned `skills/` files its
/// provisioning record holds that are still on disk. None when another
/// harness on files still writes that folder, since the files are that
/// harness's too (the provisioned rows move to it).
fn skills_left_over(
    kind: HarnessKind,
    row: &receipt::InstallRecord,
    book: &receipt::Receipt,
    provisioned: &provision::ProvisionReceipt,
    folders: &skills_placement::Folders<'_>,
) -> usize {
    let dir = skills_placement::write_folder(kind, folders);
    if skills_placement::folder_written_by_others(&dir, book, kind, folders) {
        return 0;
    }
    let built_in = crate::skill_delivery::withdrawable_skills(kind, row, book, folders).len();
    let from_domains = provisioned.harnesses.get(kind.id()).map_or(0, |state| {
        provision::recorded_skill_files_on_disk(kind, state)
    });
    built_in + from_domains
}

/// Whether a harness leaves any trace of ours: for the legacy three a
/// settings file or an installed skill, for a profile harness one of our own
/// artifacts (a file that merely exists may be another tool's; skills in a
/// folder it shares with Codex may be Codex's), a receipt row or a file of
/// its that does not parse.
fn harness_has_trace(h: &HarnessDoctor) -> bool {
    let legacy = HarnessKind::from_id(&h.name).is_none_or(|k| k.profile().is_legacy());
    if legacy {
        return h.settings_present || h.skills_installed > 0;
    }
    // Without a session hook install leaves an entry in the person's own
    // settings file and nothing else to know it by, so one that does not
    // parse says nothing about us; the receipt row does.
    let broken_mcp_counts = !has_no_session_hook(&h.name);
    h.session_start_hook
        || h.settings_parse_error.is_some()
        || (h.mcp_parse_error.is_some() && broken_mcp_counts)
        || h.mcp_entry.as_deref().is_some_and(|e| e != "missing")
        || h.pointer_present == Some(true)
        || h.skills_covered_by.is_some()
        || h.receipt_version.is_some()
}

/// Read a profile harness's JSON (or JSONC) file: `Ok(None)` when it does
/// not exist, `Err` with a sentence naming the path when it cannot be read
/// or parsed.
fn read_profile_json(path: &Path) -> Result<Option<serde_json::Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    crystalline_core::jsonc_edit::parse_value(&text)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether the session hook of ours is in a profile harness's hook file. A
/// dialect without a file has none, and `path` is then not read:
/// `harness_paths` names the config folder there.
fn check_profile_hook(
    dialect: &crystalline_core::HookDialect,
    path: &Path,
) -> Result<bool, String> {
    if dialect.file().is_none() {
        return Ok(false);
    }
    Ok(read_profile_json(path)?.is_some_and(|r| hook_dialect::session_hook_present(dialect, &r)))
}

/// The MCP file of a profile harness: its path, the entry's state and the
/// parse error, when there is one.
fn check_profile_mcp(harness: HarnessKind) -> (Option<String>, Option<String>, Option<String>) {
    let crystalline_core::McpStyle::JsonEntry { files, .. } = harness.profile().mcp else {
        return (None, None, None);
    };
    // The same choice as install, so doctor reports the file install takes.
    let files: Vec<PathBuf> = files.iter().map(|f| f.resolve()).collect();
    let path = match crate::install_profile::pick_mcp_file(harness, &files) {
        Ok(Some(path)) => path,
        Ok(None) => return (None, None, None),
        Err(broken) => {
            return (
                Some(broken.path.display().to_string()),
                None,
                Some(broken.error),
            );
        }
    };
    let shown = Some(path.display().to_string());
    match read_profile_json(&path) {
        Err(e) => (shown, None, Some(e)),
        Ok(None) => (shown, Some("missing".to_string()), None),
        Ok(Some(root)) => {
            if !root.is_object() {
                let e = format!("{}: the file does not hold a JSON object", path.display());
                return (shown, None, Some(e));
            }
            // The planner install itself runs, with the program install
            // would write now, so the two cannot disagree: an entry install
            // would rewrite (an older shape, a bare command where the
            // absolute path is wanted, a stale path) is "ours-older".
            let program = crate::install_profile::wanted_program(harness);
            let state = match crate::mcp_json::plan_mcp_install(harness, Some(&root), &program) {
                Ok((state, _)) => match state {
                    crate::mcp_json::EntryState::UpToDate => "up-to-date",
                    crate::mcp_json::EntryState::Ours => "ours-older",
                    crate::mcp_json::EntryState::Customised => "customised",
                    crate::mcp_json::EntryState::Missing => "missing",
                },
                Err(e) => return (shown, None, Some(format!("{}: {e}", path.display()))),
            };
            (shown, Some(state.to_string()), None)
        }
    }
}

/// The managed skills missing on disk that the person never had the chance
/// to decline: new in a release strictly newer than the receipt row's
/// version and not recorded by it. The next session start installs them
/// (`install::reconcile_skills` in Auto mode), so doctor must not read them
/// as removed by the person. A row without a receipt, a covered row and a
/// version that does not parse never have any.
fn pending_new_skills(
    set: &[install::ManagedSkill],
    entry: Option<&receipt::InstallRecord>,
    on_disk: impl Fn(&str) -> bool,
) -> Vec<String> {
    // The refresh reconciles skills only for a row whose skills part is
    // installed and that is not covered (a `covered:` or `covered-seed:`
    // entry), so only such a row is promised an install.
    let Some(entry) = entry.filter(|e| e.parts.skills) else {
        return Vec::new();
    };
    if entry.skills.iter().any(|s| {
        s.name.starts_with(skills_placement::COVERED_PREFIX)
            || s.name.starts_with(skills_placement::SEED_PREFIX)
    }) {
        return Vec::new();
    }
    set.iter()
        .filter(|skill| {
            !on_disk(skill.name)
                && !entry.skills.iter().any(|r| r.name == skill.name)
                && crystalline_service::instance::strictly_newer(skill.since, &entry.version)
        })
        .map(|skill| skill.name.to_string())
        .collect()
}

/// One harness's diagnostics: read its settings/hooks file read-only, check
/// the three managed hooks via [`install::harness_hook_present`] (which
/// knows each harness's file shape and session start command) and count how
/// many of [`install::managed_skills`] are present (and, of those, how many
/// were locally modified against either the embedded copy or `entry`'s
/// recorded hash) at its skills folder. `entry` is this harness's user-scope
/// install receipt record, `None` when it was never installed or predates
/// receipts.
fn check_one_harness(harness: HarnessKind, book: &receipt::Receipt) -> HarnessDoctor {
    let entry = book.find(harness.id(), "user", None);
    let profile = harness.profile();
    let is_profile = !profile.is_legacy();
    let paths = harness_paths(harness, false);

    let subagent_applies = install::subagent_start_hook_applies(harness);
    let (session_start_hook, stop_hook, prompt_hook, subagent_start_hook, settings_parse_error) =
        if is_profile {
            // The profile harnesses have a session hook and nothing else.
            match check_profile_hook(&profile.hooks, &paths.settings) {
                Ok(present) => (present, false, None, None, None),
                Err(e) => (false, false, None, None, Some(e)),
            }
        } else {
            match install::read_settings(&paths.settings) {
                Ok(root) => (
                    install::harness_hook_present(
                        harness,
                        &root,
                        "SessionStart",
                        install::session_start_command(harness),
                    ),
                    install::harness_hook_present(harness, &root, "Stop", install::STOP_COMMAND),
                    install::prompt_hook_command(harness).map(|_| {
                        install::harness_hook_present(
                            harness,
                            &root,
                            "UserPromptSubmit",
                            install::PROMPT_COMMAND,
                        )
                    }),
                    subagent_applies.then(|| {
                        install::harness_hook_present(
                            harness,
                            &root,
                            "SubagentStart",
                            install::STOP_COMMAND,
                        )
                    }),
                    None,
                ),
                Err(e) => (
                    false,
                    false,
                    Some(false),
                    subagent_applies.then_some(false),
                    Some(e.to_string()),
                ),
            }
        };

    let (mcp_path, mcp_entry, mcp_parse_error) = if is_profile {
        check_profile_mcp(harness)
    } else {
        (None, None, None)
    };
    // Without a hook file `paths.settings` is the config folder, so the MCP
    // file is the settings file shown here.
    let settings_path = match &mcp_path {
        Some(path) if has_no_session_hook(harness.id()) => PathBuf::from(path),
        _ => paths.settings.clone(),
    };
    let settings_present = settings_path.is_file();
    let (pointer_path, pointer_present) = match profile.pointer {
        crystalline_core::PointerStyle::OwnedFile { path, .. } => {
            let path = path.resolve();
            (Some(path.display().to_string()), Some(path.is_file()))
        }
        crystalline_core::PointerStyle::None => (None, None),
    };

    // Skills. A folder several harnesses write (Codex, Gemini CLI and
    // Cursor share `~/.agents/skills`) belongs to every row that writes it
    // and to no other: a row the install receipt shows as covered writes
    // nothing, and a row that never installed there does not own what
    // another harness put there. A machine with no receipt row for any of
    // the sharers keeps counting the folder from disk.
    let covered_by = entry.and_then(|e| e.skills.iter().find_map(skills_placement::covered_by));
    let sharers = || {
        HarnessKind::ALL
            .into_iter()
            .filter(move |o| *o != harness && o.profile().skills_write == profile.skills_write)
    };
    let counts_here = if covered_by.is_some() {
        false
    } else if sharers().next().is_none() {
        true
    } else {
        match entry {
            Some(e) => e
                .skills
                .iter()
                .any(|s| install::is_plain_skill_name(&s.name)),
            // A profile harness always leaves a receipt row, so without one
            // the shared folder is another harness's.
            None => !is_profile && !sharers().any(|o| book.find(o.id(), "user", None).is_some()),
        }
    };

    let recorded_hash: std::collections::HashMap<&str, &str> = entry
        .map(|e| {
            e.skills
                .iter()
                .map(|s| (s.name.as_str(), s.sha256.as_str()))
                .collect()
        })
        .unwrap_or_default();

    let mut skills_installed = 0;
    let mut skills_modified = 0;
    for &(name, content) in install::managed_skills().iter() {
        if !counts_here {
            break;
        }
        let path = paths.skills_dir.join(name).join("SKILL.md");
        if let Ok(existing) = std::fs::read(&path) {
            skills_installed += 1;
            let matches_embedded = existing == content.as_bytes();
            let matches_receipt = matches_embedded
                || recorded_hash
                    .get(name)
                    .is_some_and(|&h| h == receipt::sha256_hex(&existing));
            if !matches_receipt {
                skills_modified += 1;
            }
        }
    }

    let skills_pending = if counts_here {
        pending_new_skills(&install::managed_skill_set(), entry, |name| {
            paths.skills_dir.join(name).join("SKILL.md").is_file()
        })
    } else {
        Vec::new()
    };

    // Leftovers: every name the receipt or the static retired list still
    // remembers, deduplicated, that is not a currently managed skill and
    // whose `SKILL.md` still sits on disk. Mirrors the retirement logic in
    // `install::reconcile_skill_set` without shelling out to it.
    let managed: HashSet<&str> = install::managed_skills().iter().map(|&(n, _)| n).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut retired_leftovers = Vec::new();
    let candidate_names = entry
        .into_iter()
        .flat_map(|e| e.skills.iter().map(|s| s.name.as_str()))
        .chain(install::RETIRED_SKILLS.iter().copied());
    for name in candidate_names {
        if managed.contains(name) || !seen.insert(name) {
            continue;
        }
        // Receipt names are attacker-writable local state; this check is
        // read-only here, but the same guard keeps a hostile name out of the
        // report rather than have doctor point a person at retiring it by
        // hand. See `install::is_plain_skill_name`.
        if !install::is_plain_skill_name(name) {
            continue;
        }
        if counts_here && paths.skills_dir.join(name).join("SKILL.md").is_file() {
            retired_leftovers.push(name.to_string());
        }
    }

    HarnessDoctor {
        name: harness.id().to_string(),
        settings_path: settings_path.display().to_string(),
        settings_present,
        settings_parse_error,
        session_start_hook,
        stop_hook,
        prompt_hook,
        subagent_start_hook,
        skills_installed,
        skills_modified,
        receipt_version: entry.map(|e| e.version.clone()),
        retired_leftovers,
        mcp_path,
        mcp_entry,
        mcp_parse_error,
        pointer_path,
        pointer_present,
        skills_folder: is_profile.then(|| paths.skills_dir.display().to_string()),
        skills_covered_by: covered_by
            .map(|by| by.profile().skills_write.resolve().display().to_string()),
        skills_covered_by_id: covered_by.map(|by| by.id().to_string()),
        note: None,
        skills_pending,
        skills_delivery: None,
        skills_delivery_why: None,
        skills_list_seen_at: None,
        skills_list_seen_shown: None,
        skills_override: SkillDeliveryOverride::Auto.as_str().to_string(),
        skills_override_pending: false,
        skills_left_over: 0,
    }
}

/// The skills served over MCP ([`SkillsDoctor`]): the count and the names
/// served twice from [`skill_count::served_skill_counts`] (none while
/// `skills.serve` is off), whether copies of skill engrams went unchecked
/// and whether `ANTHROPIC_BASE_URL` is set here. `asked_none` says a running
/// server was asked for its skill engrams and none answered; only then do
/// the copies count as unchecked, since with `--config` or `--db` doctor
/// does not ask.
fn check_skills(
    cfg: &GlobalConfig,
    engram_skills: &provision::EngramSkills,
    asked_none: bool,
    anthropic_base_url_set: bool,
) -> SkillsDoctor {
    let mut doctor = SkillsDoctor {
        anthropic_base_url_set,
        engram_copies_unchecked: asked_none && engram_copies_on_files(),
        ..SkillsDoctor::default()
    };
    if cfg.skills_serve() == config::SkillsServe::Never {
        return doctor;
    }
    let counts = skill_count::served_skill_counts(cfg, engram_skills);
    doctor.served = true;
    doctor.built_in = counts.built_in;
    doctor.total = counts.total();
    doctor.over_limit = counts.over_limit();
    doctor.engrams_counted = !counts.engrams_unknown;
    doctor.biggest = counts
        .biggest(2)
        .into_iter()
        .map(|(name, count)| SkillCountDoctor { name, count })
        .collect();
    doctor.domains = counts
        .domains
        .into_iter()
        .map(|(name, count)| SkillCountDoctor { name, count })
        .collect();
    doctor.unreadable = counts.unreadable;
    doctor.clashes = counts
        .clashes
        .into_iter()
        .map(|(name, sources)| SkillClashDoctor { name, sources })
        .collect();
    doctor
}

/// Whether the provisioning record holds copies of skill engrams and some
/// installed harness gets its skills as files, so those copies matter.
fn engram_copies_on_files() -> bool {
    let Ok(record) = provision::receipt_path().and_then(|p| provision::load(&p)) else {
        return false;
    };
    if record.engram_copies.values().all(|keys| keys.is_empty()) {
        return false;
    }
    let Ok(installs) = provision::install_receipt_path() else {
        return false;
    };
    let over_mcp = provision::harnesses_with_mcp_skills(&installs);
    provision::installed_harnesses(&installs)
        .iter()
        .any(|h| !over_mcp.contains(h))
}

/// The skill delivery lines of one harness, for a harness with a receipt
/// row. `base_url_set` says `ANTHROPIC_BASE_URL` is set in doctor's shell.
fn render_skill_delivery(out: &mut String, h: &HarnessDoctor, base_url_set: bool) {
    use std::fmt::Write as _;
    let Some(delivery) = &h.skills_delivery else {
        return;
    };
    let how = if delivery == SkillDelivery::Mcp.as_str() {
        "over MCP"
    } else {
        "as files"
    };
    let reason = h
        .skills_delivery_why
        .as_deref()
        .unwrap_or(why::WHY_NO_EVIDENCE);
    let _ = writeln!(out, "    Skills: {how} - {reason}");
    if let Some(at) = &h.skills_list_seen_shown {
        let _ = writeln!(out, "    Last skill list request: {at}");
    }
    if h.skills_override != SkillDeliveryOverride::Auto.as_str() {
        let _ = writeln!(
            out,
            "    Override: {} (skills.mcp.{} in config.yaml)",
            h.skills_override, h.name
        );
    }
    if h.skills_override_pending {
        let _ = writeln!(out, "    This changes at the next session start.");
    }
    // While this shell has the variable set, a session started from it
    // removes no files, so the sentence names the start that removes them.
    let start = if base_url_set {
        "the next session start without ANTHROPIC_BASE_URL"
    } else {
        "the next session start"
    };
    match h.skills_left_over {
        0 => {}
        1 => {
            let _ = writeln!(
                out,
                "    1 skill file is still on disk. It goes at {start}."
            );
        }
        n => {
            let _ = writeln!(
                out,
                "    {n} skill files are still on disk. They go at {start}."
            );
        }
    }
}

/// The `skills:` section: the served count, its warnings and the notes.
fn render_skills(out: &mut String, s: &SkillsDoctor) {
    use std::fmt::Write as _;
    let mut lines = Vec::new();
    if s.served {
        let mut parts = vec![format!("{} built-in", s.built_in)];
        parts.extend(
            s.domains
                .iter()
                .map(|d| format!("{} from {}", d.count, d.name)),
        );
        let mut line = format!(
            "Crystalline serves {} over MCP: {}.",
            plural(s.total, "skill", "skills"),
            join_names(&parts)
        );
        if !s.engrams_counted {
            line.push_str(" Skill engrams not counted.");
        }
        lines.push(line);
        if s.over_limit {
            let most: Vec<String> = s
                .biggest
                .iter()
                .map(|d| format!("{} ({})", d.name, d.count))
                .collect();
            let mut line = format!(
                "[warning] Crystalline serves {} skills over MCP. A harness may read only the first {} of one server.",
                s.total,
                skill_count::MCP_SKILLS_PER_SERVER
            );
            if !most.is_empty() {
                line.push_str(&format!(" Most come from {}.", join_names(&most)));
            }
            lines.push(line);
        }
        for clash in &s.clashes {
            let domains: Vec<String> = clash
                .sources
                .iter()
                .filter(|source| *source != skill_count::BUILT_IN_SOURCE)
                .cloned()
                .collect();
            // Two domains' copies are renamed, one that shares a built-in's
            // name is not.
            let as_files = if domains.len() > 1 {
                " As files, each copy gets its domain's name in front."
            } else {
                ""
            };
            let by = if domains.len() < clash.sources.len() {
                format!(
                    "is built into Crystalline and also served by {}",
                    join_names(&domains)
                )
            } else {
                format!("is served by {}", join_names(&domains))
            };
            lines.push(format!(
                "[warning] The skill {} {by}. Agents see it twice.{as_files}",
                clash.name
            ));
        }
    }
    for domain in &s.unreadable {
        lines.push(format!(
            "Some skills of {domain} could not be read and were not counted."
        ));
    }
    if s.engram_copies_unchecked {
        lines.push(
            "No Crystalline server is running. Copied skill engrams were not checked and may be out of date."
                .to_string(),
        );
    }
    if s.anthropic_base_url_set {
        lines.push(
            "ANTHROPIC_BASE_URL is set in this shell. Sessions started with it remove no skill files."
                .to_string(),
        );
    }
    if lines.is_empty() {
        return;
    }
    let _ = writeln!(out, "skills:");
    for line in lines {
        let _ = writeln!(out, "  {line}");
    }
}

/// `a`, `a and b`, `a, b and c`.
fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Provisioning diagnostics: every declaring domain's decision and counts,
/// every installed harness's drift/edited/orphaned/missing counts and every
/// domain still awaiting a decision. `None` when no domain declares a
/// `Provisioning` section at all, the same "omit rather than show empty"
/// rule [`check_environment`], [`check_github`] and [`check_harnesses`]
/// follow. The domain-keyed lists (`domains`, `pending`) are filtered by
/// `--domain` through `targets`, matching how the per-domain and github
/// sections behave; the harness rollup stays whole-machine on purpose, since
/// the provisioning receipt is shared across every domain, the same way
/// `apply` reconciles them. Calls straight into [`provision::status`], which
/// only scans the filesystem and reads the provisioning receipt - it never
/// writes the receipt, never touches a harness's config directory and never
/// spawns a harness CLI, so this stays as read-only as the rest of doctor.
fn check_provisioning(
    cfg: &GlobalConfig,
    overlay: &EnvOverlay,
    targets: &[(String, DomainEntry)],
    engram_skills: &provision::EngramSkills,
) -> Result<Option<ProvisioningDoctor>> {
    if !provision::any_domain_declares(cfg) {
        return Ok(None);
    }

    let receipt_path = provision::receipt_path()
        .map_err(|e| anyhow!("could not resolve the provisioning receipt path: {e}"))?;
    let install_receipt_path = provision::install_receipt_path()
        .map_err(|e| anyhow!("could not resolve the install receipt path: {e}"))?;
    let harnesses = provision::installed_harnesses(&install_receipt_path);
    let skills_over_mcp = provision::harnesses_with_mcp_skills(&install_receipt_path);
    // Named so an env-defined domain never surfaces in `pending`: its
    // decision can never be recorded, see `provision::apply`'s doc comment.
    let env_domains: HashSet<&str> = overlay
        .env_domains()
        .map(|(name, _)| name.as_str())
        .collect();
    let mut report = provision::status(
        cfg,
        &receipt_path,
        &harnesses,
        &skills_over_mcp,
        engram_skills,
        &env_domains,
    )
    .map_err(|e| anyhow!("could not read provisioning status: {e}"))?;
    // Doctor reads no index, so a taken skill engram must not read as stale.
    provision::without_stale_skill_names(&mut report, &receipt_path);

    let selected: HashSet<&str> = targets.iter().map(|(name, _)| name.as_str()).collect();

    let domains = report
        .domains
        .iter()
        .filter(|d| d.declares && selected.contains(d.domain.as_str()))
        .map(|d| ProvisioningDomainDoctor {
            name: d.domain.clone(),
            decision: provisioning_decision_label(d.decision).to_string(),
            counts: d.counts.clone(),
            mirror_present: mirror_present(cfg, &d.domain),
            selection: d.selection.clone(),
            stale: d.stale.clone(),
            malformed: d.malformed.clone(),
        })
        .collect();

    let harnesses = report
        .harnesses
        .iter()
        .map(|h| ProvisioningHarnessDoctor {
            harness: h.harness.id().to_string(),
            installed_files: h.installed_files,
            installed_mcps: h.installed_mcps,
            drift: h.drift,
            edited: h.edited,
            orphaned: h.orphaned,
            missing: h.missing,
            covered_by: h.covered_by.map(|o| o.id().to_string()),
            skills_over_mcp: h.skills_over_mcp,
        })
        .collect();

    let pending = report
        .pending
        .iter()
        .filter(|p| selected.contains(p.domain.as_str()))
        .map(|p| ProvisioningPendingDoctor {
            domain: p.domain.clone(),
            counts: p.counts.clone(),
        })
        .collect();

    let stranded = report
        .stranded
        .iter()
        .map(|st| ProvisioningStrandedDoctor {
            harness: st.harness.id().to_string(),
            read_by: st.read_by.id().to_string(),
            folder: st.folder.display().to_string(),
            files: st.files,
        })
        .collect();

    Ok(Some(ProvisioningDoctor {
        domains,
        harnesses,
        pending,
        stranded,
    }))
}

/// Advisory tag-hygiene check: the near-duplicate tag clusters across every
/// domain this machine has registered. Read-only, mirroring
/// `check_provisioning`'s stance - it reads the vocabulary and groups it, never
/// touching a file. `None` when there is no index to read.
///
/// A domain the index holds rows for and the configuration does not register is
/// left out, because the advice is to run `crystalline tags merge` and that verb
/// will not touch such a domain: a cluster only its rows produce would be a
/// finding nobody can act on. The registrations come from `cfg`, the whole
/// effective configuration and deliberately not the `--domain` selection, which
/// would narrow this whole-index check into a different one.
///
/// The sweep is the single all-domain query it has always been unless an
/// unregistered domain is actually there; only then does it become one query
/// per registered domain, merged - the shape `Engine::vocabulary` takes for the
/// same reason, since a `Vocabulary` is aggregated counts with no domain on
/// them to filter by afterwards.
async fn check_tags(store: Option<&dyn Store>, cfg: &GlobalConfig) -> Result<Option<TagsDoctor>> {
    let Some(store) = store else {
        return Ok(None);
    };
    let indexed = store
        .domain_names()
        .await
        .map_err(|e| anyhow!("could not read the domain list: {e}"))?;
    let registered: Vec<&String> = indexed
        .iter()
        .filter(|name| cfg.domains.contains_key(*name))
        .collect();
    // The team's own list, whoever is drafting: `doctor` reports what the
    // domain has agreed on, and a word one author is trying out in a draft is
    // not that.
    let vocab = if registered.len() == indexed.len() {
        store
            .vocabulary(None, None)
            .await
            .map_err(|e| anyhow!("could not read the vocabulary: {e}"))?
    } else {
        let mut parts = Vec::with_capacity(registered.len());
        for name in registered {
            parts.push(
                store
                    .vocabulary(Some(name), None)
                    .await
                    .map_err(|e| anyhow!("could not read the vocabulary: {e}"))?,
            );
        }
        crystalline_index::merge_vocabularies(parts)
    };
    Ok(Some(TagsDoctor {
        // Fold declared aliases out first, so a cluster an alias already explains
        // is never surfaced as tag drift.
        clusters: tag_clusters_with_aliases(&vocab.tags, &vocab.aliases),
    }))
}

/// A stable human label for one [`provision::Decision`] variant, the same
/// spelling `crystalline provision status` already uses.
fn provisioning_decision_label(decision: provision::Decision) -> &'static str {
    use provision::Decision::*;
    match decision {
        Allowed => "allowed",
        Only => "only",
        Denied => "denied",
        Default => "default",
        Undecided => "undecided",
    }
}

/// Whether `name`'s artifact mirror is present at its origin state
/// directory, for a team domain with at least one out-of-subtree
/// `Provisioning` declaration. `None` when `name` is not a team domain, or is
/// one but declares no out-of-subtree path - a mirror is never expected in
/// either case. A resolved source root under `<origin_state_dir>/artifacts`
/// is exactly how [`provision::resolve_source_roots`] documents an
/// out-of-subtree decl resolving for a team domain, so its presence there is
/// the gate.
fn mirror_present(cfg: &GlobalConfig, name: &str) -> Option<bool> {
    let entry = cfg.domains.get(name)?;
    entry.origin.as_ref()?;
    let roots = provision::resolve_source_roots(name, entry);
    let mirror_root = config::origin_state_dir(name).ok()?.join("artifacts");
    roots
        .iter()
        .any(|(_, root)| root.starts_with(&mirror_root))
        .then(|| mirror_root.is_dir())
}

/// GitHub collaboration diagnostics: this machine's connection and, per team
/// domain in `targets`, whether its local origin state is present and its
/// base snapshot still matches what was recorded. Read-only: resolving the
/// token store and calling `verify_base` never write anything, so this runs
/// the same whether or not `--fix` is set. When the overlay carries
/// `CRYSTALLINE_GITHUB_TOKEN`, that store is used directly instead of probing
/// the keychain or the token file, so a headless node's diagnostics never
/// touch a credential store that variable makes irrelevant.
async fn check_github(
    cfg: &GlobalConfig,
    overlay: &EnvOverlay,
    targets: &[(String, DomainEntry)],
) -> Result<GithubDoctor> {
    let api_url = cfg.github.as_ref().and_then(|g| g.api_url.clone());
    let host = cmd::bare_host(&auth_base(api_url.as_deref()));
    // On Postgres the tokens and a saved App are sealed in the database,
    // which a report never opens: neither the keychain nor the state folder
    // is read, since neither holds them.
    let sealed = cfg.database().backend == crystalline_core::config::DatabaseBackend::Postgres;
    let (token_store, token) = match overlay.github_token() {
        None if sealed => ("vault", None),
        Some(token) => {
            let store = TokenStore::env(token, host.as_deref());
            let stored = store
                .load()
                .map_err(|e| anyhow!("could not read the saved GitHub token: {e}"))?;
            (store.kind(), stored)
        }
        // The non-env doctor read fuses the backend probe and the token load
        // into a single keychain access (down from two), the same one-read
        // path the engine uses.
        None => {
            let state_base = config::origins_state_dir()
                .map_err(|e| anyhow!("could not resolve the origins state directory: {e}"))?;
            let (store, token) = TokenStore::resolve_and_load(host.as_deref(), &state_base)
                .map_err(|e| anyhow!("could not read the saved GitHub token: {e}"))?;
            (store.kind(), token)
        }
    };

    let mut origins = Vec::new();
    for (name, entry) in targets {
        let Some(origin) = &entry.origin else {
            continue;
        };
        let dir = config::origin_state_dir(name)
            .map_err(|e| anyhow!("could not resolve origin state for '{name}': {e}"))?;
        let state = OriginState::load(&dir)
            .map_err(|e| anyhow!("could not read origin state for '{name}': {e}"))?;
        let (state_present, base_mismatches) = match &state {
            Some(s) => {
                let bad = verify_base(&dir, &s.files)
                    .map_err(|e| anyhow!("could not verify the base snapshot for '{name}': {e}"))?;
                (true, bad)
            }
            None => (false, Vec::new()),
        };
        origins.push(OriginDoctor {
            name: name.clone(),
            repo: origin.repo.clone(),
            state_present,
            base_mismatches,
            env_defined: overlay.env_domain(name).is_some(),
            evolve_home: entry
                .path
                .as_deref()
                .and_then(crystalline_core::evolve_home_at),
            evolve_home_invalid: entry
                .path
                .as_deref()
                .and_then(|root| std::fs::read_to_string(root.join("MANIFEST.md")).ok())
                .and_then(|source| {
                    let engram = crystalline_core::parse_engram(&source).ok()?;
                    crystalline_core::Manifest::from_engram(&engram, &source)
                        .declared_evolve_home()
                        .map(|declared| crystalline_core::validate_evolve_home(declared).is_err())
                })
                .unwrap_or(false),
            evolve_home_declined: dir
                .join(crystalline_remote::state::EVOLVE_HOME_DECLINED_FILE)
                .is_file(),
        });
    }

    let app = check_github_app(cfg, overlay, sealed).await;
    let share_identity = crystalline_core::config::EffectiveShareIdentity::resolve(
        cfg.github_share_identity_setting(),
        if app.is_some() {
            crystalline_core::config::GithubAppPresence::Configured
        } else {
            crystalline_core::config::GithubAppPresence::None
        },
    );
    // An App GitHub accepts is a connection of its own: reading, pulling and
    // sharing go through it without an instance token.
    let app_connected = app
        .as_ref()
        .is_some_and(|a| a.problem.is_none() && a.jwt_accepted == Some(true));
    let owner_identity_missing = share_identity.mode
        == crystalline_core::config::ShareIdentityMode::Personal
        && !share_identity.is_default()
        && !sealed
        && config::origins_state_dir().is_ok_and(|dir| {
            let owner = crystalline_remote::TokenIdentity::Personal(
                crystalline_service::engine::OWNER_IDENTITY_NAME.to_string(),
            );
            TokenStore::resolve_and_load_for(&owner, host.as_deref(), &dir)
                .is_ok_and(|(_store, token)| token.is_none())
        });
    Ok(GithubDoctor {
        owner_identity_missing,
        share_identity: share_identity.mode.as_str().to_string(),
        share_identity_reason: share_identity.reason_text().to_string(),
        connected: token.is_some() || app_connected,
        connected_through_app: token.is_none() && app_connected,
        user: token
            .as_ref()
            .and_then(|t| t.user_display())
            .map(str::to_string),
        token_store: token_store.to_string(),
        origins,
        app,
    })
}

/// What one App store read means for `doctor`: the saved App and its
/// store, or what to report instead (`None`: no App, and no section). A
/// keychain that could not be read is reported only when the marker says an
/// App for this host is saved there; without it the section stays as it was
/// before the App existed.
fn saved_app_for_doctor(
    found: Result<crystalline_remote::AppLookup, crystalline_remote::RemoteError>,
    api_url: Option<&str>,
) -> std::result::Result<(crystalline_remote::AppCredentials, &'static str), Option<Box<AppDoctor>>>
{
    use crystalline_remote::AppLookup;
    match found {
        Ok(AppLookup {
            credentials: Some(credentials),
            store,
            ..
        }) => Ok((credentials, store.kind())),
        Ok(AppLookup {
            keychain_failed: Some(reason),
            marker: Some(marker),
            ..
        }) if crystalline_service::engine::marker_names_host(&marker, api_url) => {
            Err(Some(Box::new(AppDoctor {
                source: Some("keyring".to_string()),
                problem: Some(format!(
                    "the GitHub App is saved in the keychain, which could not be read ({reason}); origin operations are refused until it answers, so unlock it, or run crystalline github app remove"
                )),
                keychain_unreadable: Some(reason),
                ..AppDoctor::default()
            })))
        }
        Ok(_) => Err(None),
        Err(e) => Err(Some(Box::new(AppDoctor {
            problem: Some(format!("the saved GitHub App could not be read: {e}")),
            ..AppDoctor::default()
        }))),
    }
}

/// How far GitHub's clock may be from this machine's before `doctor` calls
/// it a problem. The App's signed token is issued a minute in the past, so
/// a larger gap gets it refused.
const MAX_CLOCK_SKEW_SECS: i64 = 60;

/// The GitHub App checks: the credentials make an App, GitHub accepts its
/// signed token (`GET /app`), the App has the four permissions it needs,
/// the installations can be listed, the clocks
/// agree within a minute, and a webhook secret is set when
/// `service.public_url` lets webhooks in. `None` when no App is configured.
async fn check_github_app(
    cfg: &GlobalConfig,
    overlay: &EnvOverlay,
    sealed: bool,
) -> Option<AppDoctor> {
    use crystalline_remote::{GithubApp, RemoteError};

    let api_url = cfg.github.as_ref().and_then(|g| g.api_url.clone());
    let (credentials, source) = match overlay.github_app(api_url.as_deref()) {
        Some(Ok(credentials)) => (credentials, "environment"),
        Some(Err(detail)) => {
            return Some(AppDoctor {
                source: Some("environment".to_string()),
                problem: Some(RemoteError::AppCredential(detail).to_string()),
                ..AppDoctor::default()
            });
        }
        // A saved App is sealed in the database on Postgres: not read here.
        None if sealed => return None,
        None => {
            let home = crystalline_service::engine::AppHome::new(
                api_url.clone(),
                config::origins_state_dir().ok()?,
                false,
            );
            match saved_app_for_doctor(home.lookup(), api_url.as_deref()) {
                Ok(found) => found,
                Err(report) => return report.map(|report| *report),
            }
        }
    };
    let mut doctor = AppDoctor {
        source: Some(source.to_string()),
        webhook_secret_missing: cfg.service_public_url().is_some()
            && credentials.webhook_secret.is_none(),
        ..AppDoctor::default()
    };
    let mut problems = Vec::new();
    match GithubApp::new(api_url, credentials) {
        Err(e) => problems.push(e.to_string()),
        Ok(app) => {
            doctor.credentials_parse = true;
            let probe = app.probe().await;
            doctor.clock_skew_secs = probe
                .server_date
                .map(|date| date.since(time::now()).num_seconds());
            match &probe.info {
                Ok(info) => {
                    doctor.jwt_accepted = Some(true);
                    doctor.missing_permissions = info.missing_permissions().unwrap_or_default();
                    if !doctor.missing_permissions.is_empty() {
                        problems.push(format!(
                            "the GitHub App lacks the permissions {}; change them in the App's settings on GitHub (Permissions & events), then accept the new permissions on each installation",
                            doctor.missing_permissions.join(", ")
                        ));
                    }
                }
                Err(e @ RemoteError::AppCredential(_)) => {
                    doctor.jwt_accepted = Some(false);
                    problems.push(e.to_string());
                }
                Err(e) => problems.push(format!("GitHub could not be asked about the App: {e}")),
            }
            if let Some(skew) = doctor.clock_skew_secs
                && skew.abs() > MAX_CLOCK_SKEW_SECS
            {
                let (gap, way) = if skew > 0 {
                    (skew, "behind")
                } else {
                    (-skew, "ahead of")
                };
                problems.push(format!(
                    "this machine's clock is {gap} seconds {way} GitHub's; GitHub refuses the App's signed token when the clocks are more than a minute apart, so set the clock right"
                ));
            }
            if doctor.jwt_accepted == Some(true) {
                match app.installations().await {
                    Ok(_) => doctor.installations_reachable = Some(true),
                    Err(e) => {
                        doctor.installations_reachable = Some(false);
                        problems.push(format!("the App's installations could not be listed: {e}"));
                    }
                }
            }
        }
    }
    if doctor.webhook_secret_missing {
        problems.push(
            "service.public_url is set but the GitHub App has no webhook secret, so its webhook deliveries cannot be verified; save one with crystalline github app set --webhook-secret-file or CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET".to_string(),
        );
    }
    doctor.problem = (!problems.is_empty()).then(|| problems.join("; "));
    Some(doctor)
}

async fn embedding_summary(store: &dyn Store, cfg: &GlobalConfig) -> Result<serde_json::Value> {
    let coverage = store
        .embedding_coverage()
        .await
        .map_err(|e| anyhow!("could not read embedding coverage: {e}"))?;
    let reflection = store
        .embedding_coverage_of(crystalline_index::ChunkTable::Reflection)
        .await
        .map_err(|e| anyhow!("could not read reflection embedding coverage: {e}"))?;
    let configured = configured_model_id(cfg.embeddings.as_ref());
    let embedded_with_configured = coverage.embedded_for(&configured);
    let stale_chunks: usize = coverage
        .models
        .iter()
        .filter(|m| m.model != configured)
        .map(|m| m.count)
        .sum();
    // The repo behind the id, when the table recognizes it, and what the
    // cache actually holds. `local_model` matches by id or by repo whatever
    // the provider, so a remote config that happens to name a known repo
    // (the local text-embeddings-inference case Task 2 flagged) still
    // resolves here; an id the table has never heard of leaves both absent
    // rather than wrong.
    let entry = local_model(&configured);
    // NLI checkpoints share the model cache but are not embedding models: the
    // contradictions row lists them and marks them stale on its own terms, so
    // they are filtered out here rather than shown twice with two different
    // verdicts (plan correction 14).
    let cached: Vec<(String, u64)> = config::models_dir()
        .map(|dir| cached_model_dirs(&dir))
        .unwrap_or_default()
        .into_iter()
        .filter(|(repo, _)| is_embedding_listing(repo))
        .collect();
    let configured_repo = entry.map(|m| m.repo);
    let configured_model_bytes =
        configured_repo.and_then(|repo| cached.iter().find(|(r, _)| r == repo).map(|(_, b)| *b));
    let cached_models: Vec<serde_json::Value> = cached
        .iter()
        .map(|(repo, bytes)| {
            serde_json::json!({
                "repo": repo,
                "bytes": bytes,
                "stale": Some(repo.as_str()) != configured_repo,
            })
        })
        .collect();
    let local_provider = cfg
        .embeddings
        .as_ref()
        .is_none_or(|e| e.provider.trim() == "local");
    let model_snapshot = match (entry.filter(|_| local_provider), config::models_dir()) {
        // A blocking thread: a copied snapshot beside the pinned one is
        // compared by hashing both weight files.
        (Some(model), Ok(dir)) => {
            tokio::task::spawn_blocking(move || model_snapshot_summary(&dir, model))
                .await
                .ok()
                .flatten()
        }
        _ => None,
    };
    let mut summary = serde_json::json!({
        "configured_model": configured,
        "configured_repo": configured_repo,
        "model_snapshot": model_snapshot,
        "configured_model_bytes": configured_model_bytes,
        "total_chunks": coverage.total_chunks,
        "embedded_with_configured_model": embedded_with_configured,
        "stale_chunks": stale_chunks,
        "models": coverage.models,
        "cached_models": cached_models,
    });
    // Reflection chunks, only while there are any, so a report without a
    // Reflection stays as it was.
    if reflection.total_chunks > 0
        && let Some(map) = summary.as_object_mut()
    {
        map.insert(
            "reflection_chunks".to_string(),
            serde_json::json!(reflection.total_chunks),
        );
        map.insert(
            "reflection_embedded".to_string(),
            serde_json::json!(reflection.embedded_for(&configured)),
        );
    }
    Ok(summary)
}

/// Whether a cached repository belongs in the embedding listing: anything but
/// a checkpoint of the contradiction check's model table or a retired one
/// (plan correction 14). The contradictions row lists NLI checkpoints on its own terms, so a
/// checkpoint would otherwise show up twice with two different verdicts.
fn is_embedding_listing(repo: &str) -> bool {
    !crystalline_index::nli::is_nli_checkpoint(repo)
}

/// The device a daemon's status block names for its loaded model, or
/// `probed` when no daemon answered or it has no model loaded.
fn live_device(block: Option<&serde_json::Value>, probed: Option<String>) -> Option<String> {
    block
        .and_then(|b| b["device"].as_str())
        .map(str::to_string)
        .or(probed)
}

/// The model cache's stale lock folders, removed with `fix` unless the
/// instance is read-only. `None` when the cache has none or cannot be named.
fn check_model_locks(fix: bool, read_only: bool) -> Option<ModelLocksDoctor> {
    let dir = config::models_dir().ok()?;
    let stale: Vec<String> = crystalline_index::stale_model_lock_dirs(&dir)
        .into_iter()
        .map(|(repo, _)| repo)
        .collect();
    if stale.is_empty() {
        return None;
    }
    let removed = if fix && !read_only {
        crystalline_index::remove_stale_model_lock_dirs(&dir)
    } else {
        Vec::new()
    };
    Some(ModelLocksDoctor { stale, removed })
}

/// The contradictions row: the profile and its model from config, whether the
/// model's weights are in the cache (filesystem only, no index read - plan
/// correction 15, so this runs the same under a running daemon as without
/// one), and NLI checkpoints no profile uses now. `daemon_status` is `ctl
/// status`'s answer when a daemon served this run's file stamps; its
/// `pending_pairs`, `failing_pairs`, `last_error`, `load_failed`,
/// `load_retry`, `read_only`, `embedding_pending`, `embedding_model`,
/// `line_floor`, `line_floor_missing`, `lines_embedded` and `lines_eligible`
/// are read from there and never recomputed (lesson 36) - a direct read has
/// no worker, so the counts and flags stay null/false, the same shape
/// `crystalline status`'s standalone fallback reports. Only the three floor
/// fields fall back to the config's embedding model, when no daemon answers
/// or an older daemon omits them. `device` is the probed
/// device a load of the model would pick here (as for the embedding model,
/// probed, not loaded), unless the daemon has the model loaded and names its
/// device, which wins; it is reported only while a profile is on.
fn contradiction_summary(
    cfg: &GlobalConfig,
    daemon_status: Option<&serde_json::Value>,
    device: Option<String>,
) -> serde_json::Value {
    use crystalline_index::nli::{
        LOCAL_NLI_AVAILABLE, NLI_FEATURE_MISSING, NLI_MODELS, NliProfile, RETIRED_NLI_REPOS,
        nli_model, repo_weights_cached, weights_cached,
    };
    let setting = cfg.evolve_contradictions();
    let model = NliProfile::from_setting(setting).map(nli_model);
    let models_dir = config::models_dir().ok();
    let cached = |repo: &str| {
        models_dir
            .as_deref()
            .is_some_and(|dir| repo_weights_cached(dir, repo))
    };
    // The retired checkpoints of a development build count too: they are on
    // disk, no profile runs them, and the next daemon start prunes them.
    let stale: Vec<&str> = NLI_MODELS
        .iter()
        .map(|m| m.repo)
        .chain(RETIRED_NLI_REPOS)
        .filter(|repo| Some(*repo) != model.map(|m| m.repo) && cached(repo))
        .collect();
    let live = daemon_status.map(|d| &d["contradictions"]);
    let pending = live.and_then(|c| c["pending_pairs"].as_u64());
    let failing = live.and_then(|c| c["failing_pairs"].as_u64());
    let load_failed = live.is_some_and(|c| c["load_failed"].as_bool().unwrap_or(false));
    let load_retry = live.is_some_and(|c| c["load_retry"].as_bool().unwrap_or(false));
    let read_only = live.is_some_and(|c| c["read_only"].as_bool().unwrap_or(false));
    let embedding_pending = live.is_some_and(|c| c["embedding_pending"].as_bool().unwrap_or(false));
    let lines_embedded = live.and_then(|c| c["lines_embedded"].as_u64());
    let lines_eligible = live.and_then(|c| c["lines_eligible"].as_u64());
    // The daemon's own answer wins (lesson 36); the config is the fallback
    // when no daemon answers or an older daemon omits the key.
    let config_model = crystalline_index::embed::configured_model_id(cfg.embeddings.as_ref());
    let config_floor = crystalline_index::embed::line_similarity_floor(&config_model);
    let embedding_model = live
        .and_then(|c| c["embedding_model"].as_str())
        .map_or(config_model, str::to_string);
    // The daemon's flag decides which side the floor comes from: an older
    // daemon without the key falls back to the config as a whole.
    let daemon_flag = live.and_then(|c| c["line_floor_missing"].as_bool());
    let line_floor = match daemon_flag {
        Some(_) => live.and_then(|c| c["line_floor"].as_f64()),
        None => config_floor,
    };
    let line_floor_missing = daemon_flag.unwrap_or(config_floor.is_none());
    let last_error = live
        .and_then(|c| c["last_error"].as_str())
        .map(str::to_string);
    match model {
        None => serde_json::json!({
            "profile": setting, "model": null, "repo": null, "downloaded": null,
            "reason": null, "pending_pairs": null, "failing_pairs": null,
            "last_error": null, "load_failed": false, "load_retry": false,
            "read_only": read_only, "embedding_pending": false,
            "embedding_model": embedding_model, "line_floor": line_floor,
            "line_floor_missing": false, "lines_embedded": null,
            "lines_eligible": null, "stale_checkpoints": stale,
        }),
        Some(m) => {
            // The pinned commit only: the loader fetches it whatever other
            // snapshot of the repository is cached, so another commit on disk
            // is not a download the daemon will use.
            let downloaded = models_dir
                .as_deref()
                .is_some_and(|dir| weights_cached(dir, m));
            // A load failure already gets its own line from
            // `contradiction_wait_reason` (the model could not be loaded:
            // <error>); repeating `last_error` here too would print it twice.
            // "Not downloaded" alone is still correct: the weights are not on
            // disk, whatever the reason the load never finished.
            let reason = (!downloaded && !load_failed).then(|| {
                last_error.clone().unwrap_or_else(|| {
                    if LOCAL_NLI_AVAILABLE {
                        "the daemon downloads it on its first pass".to_string()
                    } else {
                        NLI_FEATURE_MISSING.to_string()
                    }
                })
            });
            serde_json::json!({
                "profile": setting, "model": m.id, "repo": m.repo, "downloaded": downloaded,
                "reason": reason, "pending_pairs": pending, "failing_pairs": failing,
                "last_error": last_error, "load_failed": load_failed,
                "load_retry": load_retry, "read_only": read_only,
                "embedding_pending": embedding_pending, "stale_checkpoints": stale,
                "device": live_device(live, device), "embedding_model": embedding_model,
                "line_floor": line_floor, "line_floor_missing": line_floor_missing,
                "lines_embedded": lines_embedded, "lines_eligible": lines_eligible,
            })
        }
    }
}

/// The cached snapshot the local model starts on, when it is not the pinned
/// commit: the same choice a daemon start makes, from the cache alone. `None`
/// when the start loads the pinned commit or downloads it. Only ever a
/// warning in the report, never a problem: a start on an older snapshot
/// works, and the index was built with it.
fn model_snapshot_summary(models_dir: &Path, model: &LocalModel) -> Option<serde_json::Value> {
    match choose_snapshot(models_dir, model) {
        SnapshotChoice::Older {
            commit,
            pinned_differs,
        } => Some(serde_json::json!({
            "commit": commit,
            "pinned": model.revision,
            "pinned_differs": pinned_differs,
        })),
        _ => None,
    }
}

/// Whole megabytes, decimal (the unit every other surface names a model's
/// size in: the release notes, deployment.md's image table), for a size
/// beside a model id.
fn mb(bytes: u64) -> String {
    format!("{} MB", bytes / 1_000_000)
}

/// The `SessionStart`/`Stop`/`UserPromptSubmit` (and, for Claude Code,
/// `SubagentStart`) hook lines and the trailing
/// "partial setup" notice, exactly as [`render_human`] prints them under a
/// harness's settings-file line. Factored out so a test can exercise the
/// rendering without building a whole [`DoctorReport`].
///
/// Copilot's `UserPromptSubmit` hook renders like the other two harnesses'
/// present/absent line, but carries a trailing note on why it does nothing
/// today whether the entry is present or absent (a hand-deleted entry is
/// exactly as inert as a present one, so the note stays), and it never
/// enters the "partial setup" count: Copilot's copy is permanently inert
/// rather than merely not yet installed, so neither its presence nor its
/// absence should ever nudge a person to "fix" a setup that already is what
/// it can be. Which harness that is comes from
/// [`install::prompt_hook_output_is_honoured`], never a string compare on
/// `h.name` here - the fact belongs beside `prompt_hook_command`, not
/// duplicated in the renderer.
fn hook_lines(h: &HarnessDoctor) -> String {
    let mut out = String::new();
    let session_hook = (!has_no_session_hook(&h.name)).then_some(h.session_start_hook);
    if let Some(present) = session_hook {
        out.push_str(&format!(
            "    SessionStart hook: {}\n",
            if present { "present" } else { "absent" }
        ));
    }
    // A profile harness has no Stop or UserPromptSubmit hook by design, so
    // only the MCP entry and, where the profile has them, the session hook
    // and the pointer file make up its setup.
    if is_profile_harness(&h.name) {
        let mcp = h.mcp_entry.as_deref().map(|e| e != "missing");
        let parts: Vec<bool> = [session_hook, mcp, h.pointer_present]
            .into_iter()
            .flatten()
            .collect();
        if parts.iter().any(|p| *p) && parts.iter().any(|p| !*p) {
            out.push_str(&format!(
                "    partial setup - run: crystalline install {}\n",
                h.name
            ));
        }
        return out;
    }
    out.push_str(&format!(
        "    Stop hook: {}\n",
        if h.stop_hook { "present" } else { "absent" }
    ));
    // Unrecognized names never reach doctor (every entry comes from
    // `check_harnesses`'s fixed `HarnessKind` list), so this defaults to
    // "honoured" only as a defensive fallback for a hand-built fixture.
    let honoured = HarnessKind::from_id(&h.name)
        .map(install::prompt_hook_output_is_honoured)
        .unwrap_or(true);
    match h.prompt_hook {
        Some(present) => {
            let note = if !honoured {
                " (Copilot does not honour a config-file prompt hook's output today)"
            } else {
                ""
            };
            out.push_str(&format!(
                "    UserPromptSubmit hook: {}{note}\n",
                if present { "present" } else { "absent" }
            ));
        }
        None => {
            // Unreachable today: every harness `check_one_harness` builds a
            // report for gets a prompt hook command
            // ([`install::prompt_hook_command`] is `Some` for all three),
            // and a parse error reads as `Some(false)`, not `None` - see
            // `HarnessDoctor::prompt_hook`'s doc. Kept as a real match arm
            // rather than a `.unwrap_or(...)`, so a future harness with no
            // `UserPromptSubmit`-shaped event at all (a `None` from
            // `prompt_hook_command` itself) renders honestly instead of
            // panicking.
            out.push_str(
                "    UserPromptSubmit hook: not available (this harness has no UserPromptSubmit output channel)\n",
            );
        }
    }
    if let Some(present) = h.subagent_start_hook {
        out.push_str(&format!(
            "    SubagentStart hook: {}\n",
            if present { "present" } else { "absent" }
        ));
    }
    let applicable: [Option<bool>; 4] = if honoured {
        [
            Some(h.session_start_hook),
            Some(h.stop_hook),
            h.prompt_hook,
            h.subagent_start_hook,
        ]
    } else {
        [Some(h.session_start_hook), Some(h.stop_hook), None, None]
    };
    let present = applicable.iter().flatten().filter(|p| **p).count();
    let expected = applicable.iter().flatten().count();
    if present > 0 && present < expected {
        out.push_str(&format!(
            "    partial setup - run: crystalline install {}\n",
            h.name
        ));
    }
    out
}

/// Whether `name` is one of the profile harnesses (Cursor, Kiro, Gemini CLI,
/// Qwen Code, OpenCode), the ones with an MCP file and no Stop or prompt hook.
fn is_profile_harness(name: &str) -> bool {
    HarnessKind::from_id(name).is_some_and(|k| !k.profile().is_legacy())
}

/// What `--merge-desktop-state` did, under `claude desktop:`.
/// "1 engram" or "N engrams", for the merge lines.
fn engrams(count: u64) -> String {
    if count == 1 {
        "1 engram".to_string()
    } else {
        format!("{count} engrams")
    }
}

fn render_merge(out: &mut String, merge: &crate::desktop_state::MergeReport) {
    use std::fmt::Write as _;
    if merge.folders.is_empty() {
        let _ = writeln!(out, "  no private Claude Desktop state to merge");
        return;
    }
    for name in &merge.registered {
        let _ = writeln!(out, "  registered {name} from Claude Desktop's state");
    }
    for key in &merge.github_carried {
        // The API address is shown, never another value: it is not a
        // secret, and it names the GitHub the token will be sent to.
        let value = match merge.github_api_url.as_deref() {
            Some(url) if key == "github.api_url" => format!(" ({url})"),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "  carried the setting {key}{value} from Claude Desktop's state"
        );
    }
    for name in &merge.already_registered {
        let _ = writeln!(
            out,
            "  {name} is already registered here the same way: left as it is"
        );
    }
    for line in &merge.kept_this_machine {
        let _ = writeln!(out, "  {line}");
    }
    for (name, count) in &merge.imported {
        let _ = writeln!(
            out,
            "  moved {} of the virtual domain {name}",
            engrams(*count)
        );
    }
    for (name, count) in &merge.kept_both {
        let _ = writeln!(
            out,
            "  {name} exists on both sides: kept this machine's copy of {}",
            engrams(*count)
        );
    }
    for conflict in &merge.conflicts {
        let _ = writeln!(out, "  [problem] {conflict}");
    }
    for line in &merge.not_moved {
        let _ = writeln!(out, "  [problem] {line}");
    }
    const TURN_ON: &str = "crystalline config set github.enabled true";
    for name in &merge.origins_copied {
        if merge.github_enabled {
            let _ = writeln!(
                out,
                "  copied the team state of {name} from Claude Desktop's state, so it updates and shares as before"
            );
        } else {
            let _ = writeln!(
                out,
                "  copied the team state of {name} from Claude Desktop's state. Team domains are turned off here: run {TURN_ON} to update and share it"
            );
        }
    }
    if !merge.private_kept.is_empty() {
        let place = if merge.renamed_to.is_some() {
            "the renamed folder"
        } else {
            "Claude Desktop's private folder"
        };
        let _ = writeln!(
            out,
            "  kept this machine's {} as they are; the private copies stay in {place}",
            merge.private_kept.join(", ")
        );
        if merge.private_kept.iter().any(|k| k == "origins") {
            let first = if merge.github_enabled {
                String::new()
            } else {
                format!("run {TURN_ON}, then ")
            };
            let _ = writeln!(
                out,
                "  team edits you did not share yet are still in the domain's folder: {first}share them with crystalline origin share, and get new team changes with crystalline origin update"
            );
        }
    }
    if let Some(to) = &merge.renamed_to {
        let _ = writeln!(
            out,
            "  renamed the private folder to {} (nothing was deleted)",
            to.display()
        );
    }
    if !merge.changed_something() {
        let _ = writeln!(out, "  the merge changed nothing");
    }
    // Last, so the reason the folder is still there closes the section.
    for folder in &merge.kept_for_problems {
        let _ = writeln!(
            out,
            "  the private folder {} was not renamed because of the problems above. Solve them, then run the merge again",
            dunce::simplified(folder).display()
        );
    }
}

/// The service's mismatches in the two places a report prints them: another
/// config file, and everything else.
fn split_mismatches(
    service: &ServiceDoctor,
) -> (
    Vec<&crystalline_service::shaping::ConfigMismatch>,
    Vec<&crystalline_service::shaping::ConfigMismatch>,
) {
    service
        .config_mismatch
        .iter()
        .partition(|mismatch| mismatch.is_config_file())
}

/// Render a report for a human.
pub fn render_human(report: &DoctorReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();

    // A configuration that does not load stopped every other check, so it
    // is the whole report.
    if let Some(error) = &report.config_error {
        let _ = writeln!(out, "config:");
        let _ = writeln!(out, "  [problem] {error}");
        let _ = writeln!(
            out,
            "  fix the file and run `crystalline doctor` again: no other check ran"
        );
        let _ = writeln!(
            out,
            "{} remaining",
            plural(report.remaining_problems(), "problem", "problems")
        );
        return out;
    }

    // Inside an app package first: every line below may read
    // the package's private copy of the state folder.
    if let Some(line) = &report.inside_package {
        let _ = writeln!(out, "inside an app package:");
        let _ = writeln!(out, "  [warning] {line}");
    }

    // The index route first, so a reader meets the reason before the thin
    // domain sections it explains. A plain direct open, and a machine with no
    // index yet, say nothing here: only a route worth knowing about does.
    match &report.index {
        IndexAccess::Daemon => {
            let _ = writeln!(
                out,
                "index: read through the running daemon, which owns the index file"
            );
        }
        IndexAccess::Unavailable { reason } => {
            let _ = writeln!(out, "index:");
            let _ = writeln!(out, "  [problem] {reason}");
        }
        IndexAccess::Absent | IndexAccess::Direct => {}
    }

    if let Some(block) = &report.durable_state {
        render_durable_state(&mut out, block);
    }

    // Another config file explains the domains below it, so it stands above
    // them and not in the service section.
    let (config_file, _) = split_mismatches(&report.service);
    if !config_file.is_empty() {
        let _ = writeln!(out, "config file:");
        for mismatch in config_file {
            let _ = writeln!(out, "  [warning] {}", mismatch.line());
        }
    }

    for d in &report.domains {
        let _ = writeln!(out, "{} ({})", d.name, d.path);
        if d.in_private_copy {
            let _ = writeln!(
                out,
                "  [problem] the running daemon does not serve this domain: Claude Desktop's private copy of the config file registers it. {}",
                crystalline_service::desktop_state::way_out(1)
            );
        } else if d.unknown_to_daemon {
            let _ = writeln!(
                out,
                "  [problem] the running daemon does not serve this domain: it does not know the name. `crystalline status` shows the config file the daemon reads"
            );
        }
        // Ownership in a shared database: who hosts this file domain. Unhosted
        // domains print nothing extra.
        if let Some(id) = &d.host_instance_id {
            let host = d.host_label.as_ref().unwrap_or(id);
            let hb = d
                .host_heartbeat_at
                .as_deref()
                .map(|h| format!(" (last heartbeat {h})"))
                .unwrap_or_default();
            let _ = writeln!(out, "  hosted by {host}{hb}");
        }
        // A rebuild that was stamped and never cleared. Nothing was destroyed -
        // the rows below are the complete ones from before it - so the finding
        // is a refresh to finish, and the command that finishes it is the one
        // that was interrupted.
        //
        // "has not finished" rather than "never finished": doctor sees no
        // activity snapshot (the markers only reach it on the direct route),
        // so it has not checked whether a rebuild is running this second and
        // must not say it is not. The remedy is the same either way - re-run
        // it - and a re-run while one is in flight waits on the store lock
        // rather than colliding.
        if let Some(started) = &d.rebuild_started {
            let _ = match d.rebuild_kind.as_deref() {
                // A wipe emptied the index before it began, so the rows here are
                // whatever its rebuild managed and every embedding is gone.
                // Saying anything else is the misreading the marker exists for.
                Some("wipe") => writeln!(
                    out,
                    "  [problem] a wipe started {started} has not finished; this domain's rows and every embedding it had were destroyed before it began. Run: crystalline reindex --full"
                ),
                Some("full") => writeln!(
                    out,
                    "  [problem] a full rebuild started {started} has not finished; this domain's rows are the ones from before it. Run: crystalline reindex --full"
                ),
                // A marker a binary older than the kind column stamped: say what
                // is known and claim nothing about the rows either way.
                _ => writeln!(
                    out,
                    "  [problem] a rebuild started {started} has not finished. Run: crystalline reindex --full"
                ),
            };
        }
        if d.is_virtual {
            match d.engrams {
                Some(n) => {
                    let _ = writeln!(
                        out,
                        "  ok (virtual, {} in the database)",
                        plural(usize::try_from(n).unwrap_or(0), "engram", "engrams")
                    );
                }
                // A virtual domain lives entirely in the index, so with no
                // route to it there is nothing to count and nothing to
                // claim.
                None => {
                    let _ = writeln!(out, "  ok (virtual, engram count not read)");
                }
            }
            continue;
        }
        if !d.path_exists {
            let _ = writeln!(out, "  [problem] domain path does not exist");
            continue;
        }
        if !d.manifest_present {
            let _ = writeln!(out, "  [problem] no MANIFEST.md at the domain root");
        }
        for p in &d.policy_problems {
            let _ = writeln!(
                out,
                "  [problem] MANIFEST {}: {} is not {}; read as {}",
                p.key,
                p.declared,
                policy_expected(&p.key),
                policy_read_as(&p.key, &p.read_as)
            );
        }
        // Said once per domain so an empty orphan and unindexed list is never
        // mistaken for a clean bill of health. The cause, and its remedy, are
        // in the index section above.
        if !d.index_checked && matches!(report.index, IndexAccess::Unavailable { .. }) {
            let _ = writeln!(
                out,
                "  index checks skipped (orphan rows, unindexed files); see the index section above"
            );
        }
        if !d.orphans.is_empty() {
            if d.orphans_removed > 0 {
                let _ = writeln!(
                    out,
                    "  removed {}: {}",
                    plural(d.orphans_removed, "orphan row", "orphan rows"),
                    d.orphans.join(", ")
                );
            } else if report.index == IndexAccess::Daemon {
                // Removing a row is a write, and this run reached the index
                // through a read verb on the daemon that holds it. Say what
                // that takes instead of pointing at a --fix that would do
                // nothing.
                let _ = writeln!(
                    out,
                    "  [problem] {} (file missing on disk): {}. The running daemon owns the index, so removing {} needs it stopped: run `crystalline ctl shutdown`, then `crystalline doctor --fix`",
                    plural(d.orphans.len(), "orphan row", "orphan rows"),
                    d.orphans.join(", "),
                    if d.orphans.len() == 1 {
                        "the row"
                    } else {
                        "them"
                    }
                );
            } else {
                let _ = writeln!(
                    out,
                    "  [problem] {} (file missing on disk), rerun with --fix to remove: {}",
                    plural(d.orphans.len(), "orphan row", "orphan rows"),
                    d.orphans.join(", ")
                );
            }
        }
        if !d.unindexed.is_empty() {
            let _ = writeln!(
                out,
                "  [problem] {} not indexed yet, run: crystalline sync --domain {}",
                plural(d.unindexed.len(), "file", "files"),
                d.name
            );
            for p in &d.unindexed {
                let _ = writeln!(out, "    {p}");
            }
        }
        if !d.unsyncable.is_empty() {
            let _ = writeln!(
                out,
                "  [problem] {} cannot be indexed until the frontmatter is fixed (verify rule E001):",
                plural(d.unsyncable.len(), "file", "files")
            );
            for f in &d.unsyncable {
                let _ = writeln!(out, "    {}: {}", f.path, f.message);
            }
        }
        if !d.encoding_issues.is_empty() {
            let _ = writeln!(
                out,
                "  [problem] {}, see verify rule E006:",
                plural(d.encoding_issues.len(), "encoding issue", "encoding issues")
            );
            for e in &d.encoding_issues {
                let _ = writeln!(out, "    {}: {}", e.path, e.message);
            }
        }
        for f in &d.duplicate_keys {
            // "rerun with --fix" only when --fix would repair the whole file;
            // otherwise every key is named for a person to fix by hand.
            let mixed = f.keys.iter().any(|k| !k.same_value);
            for (i, k) in f.keys.iter().enumerate() {
                let lines = crystalline_core::frontmatter::line_list(&k.lines);
                let many = k.lines.len() > 2;
                let _ = if f.fixed {
                    // The file parses now but is not in the index yet; the
                    // hint goes on the file's last line only.
                    // A daemon that does not serve the domain cannot index it.
                    let hint = if i + 1 == f.keys.len() && !d.unknown_to_daemon {
                        format!(", run `crystalline sync --domain {}` to index it", d.name)
                    } else {
                        String::new()
                    };
                    writeln!(out, "  fixed {}: kept one `{}` line{hint}", f.path, k.key)
                } else if !k.same_value {
                    let rest = if many { "others" } else { "other" };
                    writeln!(
                        out,
                        "  [problem] {} repeats the frontmatter key `{}` on lines {lines} with different values (verify rule E010): keep the right one and delete the {rest}",
                        f.path, k.key
                    )
                } else if mixed {
                    let which = if many { "all but one" } else { "one" };
                    writeln!(
                        out,
                        "  [problem] {} repeats the frontmatter key `{}` on lines {lines} with the same value (verify rule E010): delete {which} of the lines",
                        f.path, k.key
                    )
                } else if let Some(note) = &f.not_fixed {
                    writeln!(
                        out,
                        "  [problem] {} repeats the frontmatter key `{}` on lines {lines} with the same value (verify rule E010). {note}",
                        f.path, k.key
                    )
                } else {
                    writeln!(
                        out,
                        "  [problem] {} repeats the frontmatter key `{}` on lines {lines} with the same value (verify rule E010), rerun with --fix to keep one copy",
                        f.path, k.key
                    )
                };
            }
        }
        for f in &d.second_blocks {
            let keys = f.keys.join(", ");
            let _ = if f.fixed {
                writeln!(
                    out,
                    "  fixed {}: merged the second frontmatter block ({keys}) into the engram's own, written anew as an overwrite writes it (YAML comments and the key order are not kept)",
                    f.path
                )
            } else if let Some(note) = &f.not_fixed {
                writeln!(
                    out,
                    "  [problem] {} opens its body with a second frontmatter block on line {} ({keys}), which readers take for text (verify rule E012). {note}",
                    f.path, f.line
                )
            } else {
                writeln!(
                    out,
                    "  [problem] {} opens its body with a second frontmatter block on line {} ({keys}), which readers take for text (verify rule E012), rerun with --fix to merge it into the engram's own (the frontmatter is written anew, without YAML comments or the key order)",
                    f.path, f.line
                )
            };
        }
        for s in &d.stray_copies {
            let head = format!(
                "{} is a second copy of {}, left by an overwrite in 0.20.0.",
                s.path, s.original
            );
            let _ = if s.fixed && s.same_text {
                writeln!(
                    out,
                    "  fixed {}: deleted, it had the same text as {}",
                    s.path, s.original
                )
            } else if s.fixed {
                writeln!(
                    out,
                    "  fixed {}: took the newer text from {} and deleted the copy",
                    s.original, s.path
                )
            } else if !s.from_overwrite {
                writeln!(
                    out,
                    "  [problem] {} and {} both use the permalink {}, so only one of them can be indexed. They are not a copy left by 0.20.0, so --fix leaves them: give one of them its own permalink",
                    s.path, s.original, s.permalink
                )
            } else if let Some(note) = &s.note {
                writeln!(out, "  [problem] {head} {note}")
            } else if s.same_text {
                writeln!(
                    out,
                    "  [problem] {head} It has the same text, rerun with --fix to delete it"
                )
            } else if s.newer {
                writeln!(
                    out,
                    "  [problem] {head} It has the newer text, rerun with --fix to move it into {} and delete the copy",
                    s.original
                )
            } else {
                writeln!(
                    out,
                    "  [problem] {head} {} changed after it: compare the two, keep the right text in {} and delete the copy",
                    s.original, s.original
                )
            };
        }
        // "ok" is a claim about everything, so a domain whose index checks
        // never ran does not get to make it.
        if d.manifest_present
            && !d.unknown_to_daemon
            && d.policy_problems.is_empty()
            && d.orphans.is_empty()
            && d.unindexed.is_empty()
            && d.unsyncable.is_empty()
            && d.encoding_issues.is_empty()
            && d.duplicate_keys.iter().all(|f| f.fixed)
            && d.second_blocks.iter().all(|f| f.fixed)
            && d.stray_copies.iter().all(|s| s.fixed)
            && (d.index_checked || !matches!(report.index, IndexAccess::Unavailable { .. }))
        {
            let _ = writeln!(out, "  ok");
        }
    }
    if let Some(root) = &report.domains_root {
        render_domains_root(&mut out, root);
    }

    // Domains the index still holds rows for and the configuration does not
    // name. Kept apart from the per-domain sections above, and worded apart
    // from them: an "orphan row" there is one indexed file whose file is
    // gone, and these are whole domains. The one thing every line must say is
    // what 0.17.0's message did not, which is that the rows answer nothing
    // any more and that there is a proportionate way to end them - and the
    // one thing no line may do is promise a collection that will not happen,
    // which is why the kept reasons are matched rather than defaulted.
    if let Some(o) = &report.orphaned_rows {
        if let Some(err) = &o.error {
            // A header naming domains would claim the check found some.
            let _ = writeln!(out, "rows whose domain is gone:");
            let _ = writeln!(out, "  not checked: {err}");
        } else if o.domains.is_empty() {
            // Nothing was considered, so nothing may be called deregistered:
            // an unreadable configuration is exactly the state in which no
            // domain can be shown absent from anything.
            if let Some(skipped) = &o.skipped {
                let _ = writeln!(out, "rows whose domain is gone:");
                let _ = writeln!(out, "  not checked: {skipped}");
            }
        } else {
            let _ = writeln!(out, "domains no longer registered:");
            for d in &o.domains {
                let _ = writeln!(out, "{}", orphaned_domain_line(d));
            }
            if let Some(skipped) = &o.skipped {
                let _ = writeln!(out, "  nothing was collected: {skipped}");
            }
        }
    }

    let s = &report.service;
    let _ = writeln!(out, "service:");
    if s.lock_stale {
        let holder = stale_lock_holder_desc(s.lock_pid);
        if s.lock_removed {
            let _ = writeln!(out, "  removed stale lock file ({holder})");
        } else {
            let _ = writeln!(
                out,
                "  [problem] stale lock file ({holder}), rerun with --fix to remove"
            );
        }
    }
    if s.socket_orphaned {
        if s.socket_removed {
            let _ = writeln!(out, "  removed orphaned socket file");
        } else {
            let _ = writeln!(
                out,
                "  [problem] orphaned socket file, rerun with --fix to remove"
            );
        }
    }
    if s.daemon_unresponsive {
        let pid = s
            .lock_pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        if s.daemon_dislodged {
            let _ = writeln!(
                out,
                "  dislodged an unresponsive daemon (pid {pid}); the next client starts a fresh one"
            );
        } else {
            let _ = writeln!(
                out,
                "  [problem] daemon unresponsive (pid {pid} per its record): it holds the index lock but answers nothing on its socket. A connecting client will replace it, or rerun with --fix"
            );
        }
    }
    if let Some(detail) = &s.holder_unknown {
        let _ = writeln!(out, "  [problem] {detail}");
    }
    let (_, other_mismatches) = split_mismatches(s);
    // Where the daemon runs (#115). Its warnings never count as problems,
    // but a section that has one does not say "ok" either.
    let warnings = s
        .runs_in
        .as_ref()
        .map(|runs_in| runs_in.warnings())
        .unwrap_or_default();
    if !s.lock_stale
        && !s.socket_orphaned
        && !s.daemon_unresponsive
        && s.holder_unknown.is_none()
        && warnings.is_empty()
        && other_mismatches.is_empty()
    {
        let _ = writeln!(out, "  ok");
    }
    // Facts first, then what they may cause.
    if let Some(runs_in) = &s.runs_in {
        for line in runs_in.details() {
            let _ = writeln!(out, "  {line}");
        }
    }
    for warning in &warnings {
        let _ = writeln!(out, "  [warning] {warning}");
    }
    for mismatch in other_mismatches {
        let _ = writeln!(out, "  [warning] {}", mismatch.line());
    }
    if let Some(mcp) = &s.auth_mcp {
        let _ = writeln!(out, "  auth.mcp: {mcp}");
    }
    if let Ok(log_path) = config::daemon_log_path() {
        let _ = writeln!(out, "  daemon log: {}", log_path.display());
    }

    if let Some(task) = &report.daemon_task {
        let _ = writeln!(out, "daemon task:");
        let fix_error = |out: &mut String| {
            if let Some(error) = &task.error {
                let _ = writeln!(out, "  --fix could not register it: {error}");
            }
        };
        match (&task.finding, &task.gone_command, &task.registered_now) {
            (Some(TaskFinding::Refused(name)), _, Some(new)) => {
                let _ = writeln!(
                    out,
                    "  registered the task {new} for this user. Task Scheduler had refused to say whether the task {name} exists ({})",
                    task.refused.as_deref().unwrap_or("no reason given")
                );
            }
            (_, _, Some(name)) => {
                let _ = writeln!(out, "  registered the task {name} for this user");
            }
            (Some(TaskFinding::Ready(name)), None, _) => {
                let _ = writeln!(out, "  ok ({name})");
            }
            (Some(TaskFinding::Ready(name)), Some(command), _) if is_machine_task(name) => {
                let _ = writeln!(
                    out,
                    "  [problem] the task {name} starts {command}, which is gone. Repair or reinstall Crystalline with the MSI, or ask an administrator to remove the task."
                );
            }
            (Some(TaskFinding::Ready(name)), Some(command), _) => {
                let _ = writeln!(
                    out,
                    "  [problem] the task {name} starts {command}, which is gone. Run crystalline doctor --fix to register it again."
                );
                fix_error(&mut out);
            }
            (Some(TaskFinding::ForOthers(name)), _, _) if is_machine_task(name) => {
                let _ = writeln!(
                    out,
                    "  [problem] the task {name} does not run for this user. Ask an administrator to repair or remove it."
                );
            }
            (Some(TaskFinding::ForOthers(name)), _, _) => {
                let _ = writeln!(
                    out,
                    "  [problem] the task {name} does not run for this user, so Claude Desktop cannot start the daemon. Run crystalline doctor --fix to register one for you"
                );
                fix_error(&mut out);
            }
            (Some(TaskFinding::Refused(name)), _, _) => {
                let _ = writeln!(
                    out,
                    "  [problem] Task Scheduler refused to say whether the task {name} exists ({}), so doctor cannot tell whether Claude Desktop can start the daemon. Ask an administrator to check the task.",
                    task.refused.as_deref().unwrap_or("no reason given")
                );
                fix_error(&mut out);
            }
            (Some(TaskFinding::Missing) | None, _, _) => {
                let _ = writeln!(
                    out,
                    "  [problem] the task {} is missing, so Claude Desktop cannot start the daemon. Run crystalline doctor --fix to register it for you, or install the newest MSI",
                    crystalline_service::daemon_task::MACHINE_TASK_NAME
                );
                fix_error(&mut out);
            }
        }
        if let Some(old) = &task.moved_old {
            let _ = writeln!(
                out,
                "  removed the task {old}, which had the name from Crystalline 0.24.0"
            );
        } else if let (Some(old), Some(why)) = (&task.old_name, &task.old_refused) {
            let _ = writeln!(
                out,
                "  [problem] --fix could not remove the task {old}, which has the name from Crystalline 0.24.0 ({why})"
            );
        } else if let Some(old) = &task.old_name {
            // Beside another ready task --fix only removes it (task_fix).
            let ready_other = match (&task.finding, &task.gone_command) {
                (Some(TaskFinding::Ready(name)), None) if !name.eq_ignore_ascii_case(old) => {
                    Some(name)
                }
                _ => None,
            };
            let _ = if let Some(ready) = ready_other {
                writeln!(
                    out,
                    "  [warning] the task {old} has the name from Crystalline 0.24.0. The task {ready} starts the daemon for this user, so run crystalline doctor --fix to remove it"
                )
            } else {
                writeln!(
                    out,
                    "  [warning] the task {old} has the name from Crystalline 0.24.0. Run crystalline doctor --fix to give it a name with this account's SID"
                )
            };
            // The match above says --fix's error only for a problem.
            if matches!(
                (&task.finding, &task.gone_command, &task.registered_now),
                (Some(TaskFinding::Ready(_)), None, None)
            ) {
                fix_error(&mut out);
            }
        }
    }
    if !report.desktop_states.is_empty() || report.merge.is_some() {
        let _ = writeln!(out, "claude desktop:");
        for state in &report.desktop_states {
            let _ = writeln!(
                out,
                "  [problem] {}",
                crate::desktop_state::describe_line(state)
            );
            if let Some(line) = crate::desktop_state::unserved_line(state) {
                let _ = writeln!(out, "  [problem] {line}");
            }
        }
        // A merge stopped before its first folder has nothing to say but
        // the reason it stopped.
        if let Some(merge) = &report.merge
            && (report.merge_error.is_none() || !merge.folders.is_empty())
        {
            render_merge(&mut out, merge);
        }
        if let Some(e) = &report.merge_error {
            let _ = writeln!(out, "  [problem] {e}");
        }
        if report.merge.is_none() {
            let _ = writeln!(
                out,
                "  quit Claude Desktop, then run crystalline doctor --fix --merge-desktop-state to merge it into this machine's state (the folder is renamed, never deleted)"
            );
        }
    }

    if let Some(e) = &report.environment {
        let _ = writeln!(out, "environment:");
        if let Some(path) = &e.config_path_var {
            let _ = writeln!(out, "  CRYSTALLINE_CONFIG points at {path}");
        }
        for o in &e.overrides {
            let _ = writeln!(out, "  {} overrides {} = {}", o.var, o.key, o.value);
        }
        for d in &e.domains {
            match &d.origin {
                Some(origin) => {
                    let _ = writeln!(
                        out,
                        "  {} defines domain '{}' at {} (origin {origin})",
                        d.var, d.name, d.path
                    );
                }
                None => {
                    let _ = writeln!(out, "  {} defines domain '{}' at {}", d.var, d.name, d.path);
                }
            }
        }
        if e.github_token {
            let _ = writeln!(
                out,
                "  CRYSTALLINE_GITHUB_TOKEN provides the GitHub token (read-only)"
            );
        }
    }

    if let Some(g) = &report.github {
        let _ = writeln!(out, "github:");
        let _ = writeln!(
            out,
            "  shares run on: {} identity ({})",
            g.share_identity, g.share_identity_reason
        );
        if g.owner_identity_missing {
            let _ = writeln!(
                out,
                "  this machine's owner has no GitHub identity, so a scheduled reflect or evolve run cannot share and its changes stay here; run: crystalline connect github --personal, or set github.share_identity to instance"
            );
        }
        if g.connected_through_app {
            let _ = writeln!(
                out,
                "  connected through the GitHub App (no instance sign-in on file)"
            );
        } else if g.connected && g.token_store == "environment" {
            let _ = writeln!(
                out,
                "  connected via CRYSTALLINE_GITHUB_TOKEN (environment token store)"
            );
        } else if g.connected {
            let _ = writeln!(
                out,
                "  connected as {} ({} token store)",
                g.user.as_deref().unwrap_or("?"),
                g.token_store
            );
        } else if g.token_store == "vault" {
            let _ = writeln!(
                out,
                "  the GitHub tokens are sealed in the database; the active instance reports them (crystalline status there)"
            );
        } else {
            let _ = writeln!(
                out,
                "  not connected ({} token store). Run: crystalline connect github",
                g.token_store
            );
        }
        if let Some(app) = &g.app {
            let source = app.source.as_deref().unwrap_or("?");
            match &app.problem {
                Some(problem) => {
                    let _ = writeln!(out, "  [problem] GitHub App ({source}): {problem}");
                }
                None => {
                    let mut passed = vec!["key parses"];
                    if app.jwt_accepted == Some(true) {
                        passed.push("signed token accepted");
                    }
                    if app.installations_reachable == Some(true) {
                        passed.push("installations reachable");
                    }
                    if app.clock_skew_secs.is_some() {
                        passed.push("clock within a minute of GitHub's");
                    }
                    let _ = writeln!(out, "  GitHub App ({source}): {}", passed.join(", "));
                }
            }
        }
        if g.origins.is_empty() {
            let _ = writeln!(out, "  no team domains connected to an origin");
        }
        for o in &g.origins {
            if !o.state_present && o.env_defined {
                let _ = writeln!(
                    out,
                    "  {} ({}): env-defined team domain, bootstraps itself when the daemon connects",
                    o.name, o.repo
                );
            } else if !o.state_present {
                let _ = writeln!(
                    out,
                    "  [problem] {} ({}): no origin state on disk; add the domain from its origin first",
                    o.name, o.repo
                );
            } else if !o.base_mismatches.is_empty() {
                let _ = writeln!(
                    out,
                    "  [problem] {} ({}): {} missing or modified: {}",
                    o.name,
                    o.repo,
                    plural(
                        o.base_mismatches.len(),
                        "base snapshot file",
                        "base snapshot files"
                    ),
                    o.base_mismatches.join(", ")
                );
            } else {
                let _ = writeln!(out, "  {} ({}): ok", o.name, o.repo);
            }
            // A warning, not a problem: a team domain worked by one runner
            // is fine without a home, and only the operator knows that.
            if o.evolve_home_declined {
                let _ = writeln!(
                    out,
                    "  warning: the team declined this instance's evolve_home claim for {}, so every clone of this team domain may run a scheduled evolve. To claim it again, unset evolve_home here (configure) and run evolve.",
                    o.name
                );
            } else if o.evolve_home_invalid {
                let _ = writeln!(
                    out,
                    "  warning: {} has an evolve_home that is not a server address (verify reports it as M013), so every clone of this team domain may run a scheduled evolve. Remove the line, and the first scheduled evolve run at an instance with service.public_url claims the home.",
                    o.name
                );
            } else if o.evolve_home.is_none() {
                let _ = writeln!(
                    out,
                    "  warning: {} has no evolve_home yet, so every clone of this team domain may run a scheduled evolve. The first scheduled evolve run (crystalline evolve run) at an instance with service.public_url claims it.",
                    o.name
                );
            }
        }
    }

    if let Some(e) = &report.embeddings {
        let repo = e["configured_repo"].as_str();
        let size = e["configured_model_bytes"].as_u64();
        let named = match (repo, size) {
            (Some(r), Some(b)) => format!(" ({r}, {} on disk)", mb(b)),
            (Some(r), None) => format!(" ({r}, not downloaded)"),
            _ => String::new(),
        };
        let reflection = match e["reflection_chunks"].as_u64().filter(|n| *n > 0) {
            Some(n) => format!(
                ", {} ({} embedded)",
                plural(n as usize, "reflection chunk", "reflection chunks"),
                e["reflection_embedded"].as_u64().unwrap_or(0)
            ),
            None => String::new(),
        };
        let _ = writeln!(
            out,
            "embeddings: {}/{} chunks embedded with '{}'{named} ({} from a different model){reflection}",
            e["embedded_with_configured_model"],
            e["total_chunks"],
            e["configured_model"].as_str().unwrap_or_default(),
            plural(
                e["stale_chunks"].as_u64().unwrap_or(0) as usize,
                "stale chunk",
                "stale chunks"
            )
        );
        if let Some(cached) = e["cached_models"].as_array().filter(|c| !c.is_empty()) {
            let listed: Vec<String> = cached
                .iter()
                .map(|m| {
                    let mark = if m["stale"] == serde_json::Value::Bool(true) {
                        " [stale]"
                    } else {
                        ""
                    };
                    format!(
                        "{} {}{mark}",
                        m["repo"].as_str().unwrap_or_default(),
                        mb(m["bytes"].as_u64().unwrap_or(0))
                    )
                })
                .collect();
            // Weights this install no longer uses: on a writable instance
            // running a local model, the next daemon start removes them;
            // a read-only instance or a remote provider never prunes, so
            // there they stay marked stale until someone clears them by hand.
            let _ = writeln!(out, "  cached models: {}", listed.join("; "));
        }
        // A start on an older cached snapshot: a warning, never counted in
        // `remaining_problems`, because the model works and the index was
        // built with it.
        if let Some(snap) = e["model_snapshot"].as_object() {
            let commit = snap["commit"].as_str().unwrap_or_default();
            let pinned = snap["pinned"].as_str().unwrap_or_default();
            if snap["pinned_differs"] == serde_json::Value::Bool(true) {
                let _ = writeln!(
                    out,
                    "  warning: the model runs on cached commit {commit}; the pinned commit {pinned} is cached too, but its weights or tokenizer differ, so it is not used (switching would need the index re-embedded)"
                );
            } else {
                let _ = writeln!(
                    out,
                    "  warning: the model runs on cached commit {commit}, not the pinned commit {pinned}; once it is downloaded, the next start uses it if its weights and tokenizer are the same (run `crystalline model download` to update)"
                );
            }
        }
        // The coverage figure never goes out bare while a rebuild is
        // unfinished: the incident was a coverage number read as normal when it
        // was the middle of something. Coverage can only ever rise across a
        // rebuild now, and saying so is what stops the number being misread in
        // the other direction too.
        let unfinished: Vec<&DomainDoctor> = report
            .domains
            .iter()
            .filter(|d| d.rebuild_started.is_some())
            .collect();
        let names = unfinished
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        // One unfinished wipe is enough to make the whole figure a post-wipe
        // one: the wipe emptied the index, not one domain's corner of it.
        let wiped = unfinished
            .iter()
            .any(|d| d.rebuild_kind.as_deref() == Some("wipe"));
        if wiped {
            let _ = writeln!(
                out,
                "  counted while an unfinished wipe of {names} stands; the wipe destroyed every embedding before it began, so this figure is what has been re-embedded since, not the one from before it"
            );
        } else if !unfinished.is_empty() {
            let _ = writeln!(
                out,
                "  counted while an unfinished rebuild of {names} stands; nothing was destroyed, so this figure is the one from before it"
            );
        }
    } else {
        // Absent for three different reasons, and a person acts on each of
        // them differently, so none of them may print as "no index yet".
        match &report.index {
            IndexAccess::Daemon => {
                let _ = writeln!(
                    out,
                    "embeddings: not read here, the running daemon owns the index; run: crystalline status"
                );
            }
            IndexAccess::Unavailable { .. } => {
                let _ = writeln!(
                    out,
                    "embeddings: not read, the index checks did not run (see the index section above)"
                );
            }
            IndexAccess::Absent | IndexAccess::Direct => {
                let _ = writeln!(out, "embeddings: no index yet");
            }
        }
    }
    // The running daemon's device when it has the model loaded, probed
    // otherwise (see `DoctorReport::embedding_device`).
    if let Some(device) = &report.embedding_device {
        let _ = writeln!(out, "  device: {device}");
    }
    for line in report.gpu_addon.iter().flat_map(|said| said.lines()) {
        let _ = writeln!(out, "  {line}");
    }

    if let Some(c) = &report.contradictions {
        match c["model"].as_str() {
            None => {
                let unknown = c["profile"]
                    .as_str()
                    .and_then(crystalline_index::nli::unknown_setting_note);
                match unknown {
                    Some(note) => {
                        let _ = writeln!(out, "contradictions: off ({note})");
                    }
                    None => {
                        let _ = writeln!(out, "contradictions: off");
                    }
                }
            }
            Some(model) => {
                let state = match (c["downloaded"].as_bool(), c["reason"].as_str()) {
                    (Some(true), _) => "downloaded".to_string(),
                    (_, Some(reason)) => format!("not downloaded: {reason}"),
                    _ => "not downloaded".to_string(),
                };
                let pending = match c["pending_pairs"].as_u64() {
                    Some(n) => format!("{n} {} pending", crate::cmd::pair_word(n)),
                    None => "not counted yet".to_string(),
                };
                let mut line = format!(
                    "contradictions: {}, {model} ({state}), {pending}",
                    c["profile"].as_str().unwrap_or_default()
                );
                line.push_str(&crate::cmd::lines_embedded_suffix(c));
                if let Some(reason) = crate::cmd::contradiction_wait_reason(c) {
                    line.push_str(&format!(", {reason}"));
                }
                let _ = writeln!(out, "{line}");
                if let Some(remedy) = crate::cmd::contradiction_reload_remedy(c) {
                    for l in remedy {
                        let _ = writeln!(out, "{l}");
                    }
                }
                // The daemon's loaded model or the probe, like the embedding
                // model's device line.
                if let Some(device) = c["device"].as_str() {
                    let _ = writeln!(out, "  device: {device}");
                }
            }
        }
        if let Some(stale) = c["stale_checkpoints"].as_array().filter(|s| !s.is_empty()) {
            let names: Vec<&str> = stale.iter().filter_map(|v| v.as_str()).collect();
            let _ = writeln!(
                out,
                "  {} no profile uses now, still on disk: {}",
                plural(names.len(), "stale NLI checkpoint", "stale NLI checkpoints"),
                names.join(", ")
            );
        }
    }

    if let Some(locks) = &report.model_locks {
        if locks.removed.is_empty() {
            let _ = writeln!(
                out,
                "model cache: lock folders of models that are not cached any more: {} (crystalline doctor --fix removes them)",
                locks.stale.join(", ")
            );
        } else {
            let _ = writeln!(
                out,
                "model cache: removed the lock folders of models that are not cached any more: {}",
                locks.removed.join(", ")
            );
        }
    }
    if let Some(harnesses) = &report.harnesses {
        let base_url_set = report
            .skills
            .as_ref()
            .is_some_and(|s| s.anthropic_base_url_set);
        let _ = writeln!(out, "harnesses:");
        for h in harnesses {
            let _ = writeln!(out, "  {} ({})", h.name, h.settings_path);
            if let Some(err) = &h.settings_parse_error {
                let _ = writeln!(
                    out,
                    "    [problem] settings file could not be read or is not valid JSON: {err}"
                );
            }
            if let Some(err) = &h.mcp_parse_error
                && h.settings_parse_error.as_ref() != Some(err)
            {
                let _ = writeln!(
                    out,
                    "    [problem] MCP file could not be read or is not valid JSON: {err}"
                );
            }
            if h.settings_parse_error.is_none() {
                let other_trace = h.mcp_entry.as_deref().is_some_and(|e| e != "missing")
                    || h.pointer_present == Some(true);
                if !h.settings_present && !other_trace && !has_no_session_hook(&h.name) {
                    let _ = writeln!(out, "    not installed (no settings/hooks file yet)");
                } else {
                    out.push_str(&hook_lines(h));
                }
            }
            if let Some(state) = &h.mcp_entry {
                let at = h
                    .mcp_path
                    .as_deref()
                    .map(|p| format!(" ({p})"))
                    .unwrap_or_default();
                let _ = writeln!(out, "    MCP entry: {state}{at}");
                if state == "ours-older" {
                    let _ = writeln!(
                        out,
                        "    [problem] the MCP entry differs from what install writes now (an older shape, a bare command or a stale path). Run: crystalline install {}",
                        h.name
                    );
                }
            }
            if let (Some(path), Some(present)) = (&h.pointer_path, h.pointer_present) {
                let _ = writeln!(
                    out,
                    "    pointer file: {} ({path})",
                    if present { "present" } else { "absent" }
                );
            }
            if let Some(folder) = &h.skills_covered_by {
                let _ = writeln!(out, "    skills: covered by {folder}");
            } else if h.skills_installed > 0 {
                let modified = if h.skills_modified > 0 {
                    format!(", {} locally modified", h.skills_modified)
                } else {
                    String::new()
                };
                let _ = writeln!(
                    out,
                    "    skills: {}/{} installed{modified}",
                    h.skills_installed,
                    install::managed_skills().len()
                );
            } else {
                let _ = writeln!(out, "    skills: none installed");
            }
            // What refreshes this install: its session hook, or without one
            // the start of its MCP server, which can be a while off, so the
            // command that does it now stands beside it. An install never
            // updates the skills of a harness that covers this one.
            let at_mcp_start = has_no_session_hook(&h.name).then(|| {
                let name =
                    HarnessKind::from_id(&h.name).map_or("the harness", |k| k.display_name());
                let now = match &h.skills_covered_by_id {
                    Some(by) => format!("its skills come with `crystalline install {by}`"),
                    None => format!("or now with `crystalline install {}`", h.name),
                };
                format!("when {name} next starts the MCP server, {now}")
            });
            if !h.skills_pending.is_empty() {
                let when = match &at_mcp_start {
                    Some(start) => format!("installed {start}"),
                    None => "the next session start installs it".to_string(),
                };
                let _ = writeln!(
                    out,
                    "    not installed yet: {} (new in this version, {when})",
                    h.skills_pending.join(", ")
                );
            }
            render_skill_delivery(&mut out, h, base_url_set);
            if let Some(note) = &h.note {
                let _ = writeln!(out, "    {note}");
            }
            if let Some(v) = &h.receipt_version
                && v != env!("CARGO_PKG_VERSION")
            {
                let when = at_mcp_start.as_deref().unwrap_or("at next session start");
                let _ = writeln!(
                    out,
                    "    installed by {v}, this binary is {} (refreshes {when})",
                    env!("CARGO_PKG_VERSION")
                );
            }
            for name in &h.retired_leftovers {
                let _ = writeln!(
                    out,
                    "    leftover retired skill: {name} (crystalline install removes it)"
                );
            }
        }
    }

    if let Some(d) = &report.claude_desktop {
        render_claude_desktop(&mut out, d);
    }

    if let Some(p) = &report.provisioning {
        let _ = writeln!(out, "provisioning:");
        for d in &p.domains {
            let _ = writeln!(
                out,
                "  {}: {}, {}",
                d.name,
                crate::cmd::decision_words(&d.decision),
                render_provision_counts(&d.counts)
            );
            if let Some(mirror) = d.mirror_present {
                let _ = writeln!(
                    out,
                    "    artifact mirror: {}",
                    if mirror {
                        "present"
                    } else {
                        "not pulled down yet"
                    }
                );
            }
            let in_except = |name: &str| {
                matches!(
                    &d.selection,
                    Some(crystalline_core::config::Provision::All { except, .. })
                        if except.iter().any(|e| e == name)
                )
            };
            for name in &d.stale {
                let _ = writeln!(
                    out,
                    "    [warning] stale: {}",
                    crate::cmd::stale_sentence(&d.name, name, in_except(name))
                );
            }
            for name in &d.malformed {
                let _ = writeln!(
                    out,
                    "    [warning] malformed: {}",
                    crate::cmd::malformed_sentence(name)
                );
            }
        }
        for h in &p.harnesses {
            if let Some(owner) = &h.covered_by {
                let _ = writeln!(out, "  {}: covered by {owner}", h.harness);
                continue;
            }
            let _ = writeln!(
                out,
                "  {}: {} installed, {} installed, {} drifted, {} edited, {} orphaned, {} missing",
                h.harness,
                plural(h.installed_files, "file", "files"),
                plural(h.installed_mcps, "mcp", "mcps"),
                h.drift,
                h.edited,
                h.orphaned,
                h.missing
            );
        }
        for st in &p.stranded {
            let _ = writeln!(
                out,
                "  [problem] {}: {} left in {}, which {} still reads - run `crystalline provision` to retire {}.",
                st.harness,
                plural(
                    st.files,
                    "provisioned skill file",
                    "provisioned skill files"
                ),
                st.folder,
                st.read_by,
                if st.files == 1 { "it" } else { "them" }
            );
        }
        if !p.pending.is_empty() {
            let _ = writeln!(out, "  awaiting a decision:");
            for pd in &p.pending {
                let _ = writeln!(
                    out,
                    "    {}: {} - run `crystalline provision allow {}`, `deny {}` or pick with `take` or `skip`.",
                    pd.domain,
                    render_provision_counts(&pd.counts),
                    pd.domain,
                    pd.domain
                );
            }
        }
    }

    if let Some(skills) = &report.skills {
        render_skills(&mut out, skills);
    }

    render_names(
        &mut out,
        report.names.as_ref(),
        &report.case_twins,
        report.fix,
    );

    if let Some(rename) = &report.rename {
        render_rename(&mut out, rename);
    }

    render_kept(&mut out, &report.kept);

    render_overdue(&mut out, &report.reflection_overdue);

    if !report.agents_need_auth_mcp.is_empty()
        || !report.agent_tokens_ending.is_empty()
        || !report.agents_without_token.is_empty()
        || report.agents_not_checked.is_some()
    {
        let _ = writeln!(out, "agents:");
        if let Some(note) = &report.agents_not_checked {
            let _ = writeln!(out, "  {note}");
        }
        if !report.agents_need_auth_mcp.is_empty() {
            let _ = writeln!(out, "  {}", agents_line(&report.agents_need_auth_mcp));
        }
        for token in &report.agent_tokens_ending {
            let _ = writeln!(out, "  {}", ending_token_line(token));
        }
        for agent in &report.agents_without_token {
            let _ = writeln!(out, "  {}", no_token_line(agent));
        }
    }

    // Advisory tag hygiene: near-duplicate clusters, never a counted problem.
    if let Some(t) = &report.tags
        && !t.clusters.is_empty()
    {
        let _ = writeln!(out, "tags:");
        for c in &t.clusters {
            let _ = writeln!(
                out,
                "  near-duplicate: {} ({}) - consolidate with `crystalline tags merge`.",
                c.tags.join(", "),
                c.reason
            );
        }
    }

    for source in &report.sources {
        let row = &source.row;
        let _ = writeln!(
            out,
            "source {} ({}) as {} ({})",
            row.name, row.url, row.account, row.kind
        );
        if let Some(store) = &row.credential_store {
            let _ = writeln!(out, "  credential: {store}");
        }
        if let Some(at) = &row.expires_at {
            let _ = writeln!(out, "  access token valid until {at}, renewed on its own");
        }
        for hidden in &row.shadowed {
            let _ = writeln!(out, "  {}", hidden.note);
        }
        for skipped in &row.skipped {
            let _ = writeln!(out, "  {}", skipped.note);
        }
        // A note, never a problem: the name is kept and taken once the
        // server offers it.
        for name in &row.not_offered {
            let _ = writeln!(
                out,
                "  note: '{name}' is on the list, but the server does not offer it to {} (missing rights, or not there yet)",
                row.account
            );
        }
        match &source.problem {
            Some(problem) => {
                let _ = writeln!(out, "  PROBLEM: {problem}");
                if let Some(detail) = &row.error_detail {
                    let _ = writeln!(out, "  the server wrote: {detail}");
                }
            }
            None => {
                let _ = writeln!(
                    out,
                    "  the server answers; {} mounted",
                    plural(row.mounts.len(), "domain", "domains")
                );
            }
        }
    }

    if let Some(update) = &report.update {
        let _ = writeln!(out, "update:");
        let _ = writeln!(out, "  install: {}", update.lines[0]);
        let _ = writeln!(out, "  {}", update.lines[1]);
    }

    let remaining = report.remaining_problems();
    let _ = writeln!(
        out,
        "{} remaining",
        plural(remaining, "problem", "problems")
    );
    out
}

/// Render an artifact-kind-to-count map as `"2 skills, 1 mcps"`, or `"no
/// artifacts"` when empty - the doctor-local twin of `cmd::format_counts`,
/// operating on the typed map `provision::status` returns rather than a JSON
/// value.
/// One line for one domain the index holds rows for and nobody registers.
///
/// Every branch is written to stay true of the state it describes: only a row
/// something will actually collect is promised a collection, and a reason this
/// build cannot read gets a sentence that asserts nothing about it.
fn orphaned_domain_line(d: &OrphanedDomainDoctor) -> String {
    let name = &d.name;
    let one = d.engrams == 1;
    let rows = plural(
        usize::try_from(d.engrams).unwrap_or(0),
        "engram row",
        "engram rows",
    );
    // What the sentences after the count call those rows.
    let (they_are, them, they_stay) = if one {
        ("It is", "it", "it stays")
    } else {
        ("They are", "them", "they stay")
    };
    let they_are_lower = if one { "it is" } else { "they are" };
    let age = match d.age_days {
        Some(days) => format!(
            "last seen registered {} ago",
            plural(usize::try_from(days).unwrap_or(0), "day", "days")
        ),
        // Not an age of zero: an index inherited from a version that never
        // recorded a registration has no evidence either way.
        None => "never seen registered by this version".to_string(),
    };
    if d.collected {
        let row = if d.row_dropped {
            ", and dropped its empty row so the name is free again"
        } else {
            ""
        };
        return format!(
            "  collected {rows} of '{name}' ({age}); the files on disk are untouched{row}"
        );
    }
    // An empty row left behind, a file domain's or a virtual one's: the only
    // thing at stake is the name it holds.
    if !d.collectable {
        if d.row_dropped {
            return format!(
                "  dropped the empty row of removed domain '{name}'; the name is free again"
            );
        }
        if d.row_droppable {
            return format!(
                "  {name}: an empty row left behind by a removed domain ({age}). It holds the name '{name}' against a rename or an adoption; `crystalline doctor --fix` drops it"
            );
        }
    }
    if d.collectable {
        return format!(
            "  [problem] {name}: {rows}, {age}. {they_are} not served any more and will be collected; to clear {them} now run: crystalline doctor --fix"
        );
    }
    match d.kept.as_deref().and_then(KeptReason::from_word) {
        Some(KeptReason::Virtual) => format!(
            "  {name}: {rows} in a virtual domain, {age}. {they_are} not served any more, and a virtual domain's rows are its only copy, so nothing collects {them} on its own: end it with `crystalline domain remove {name} --purge`, which asks first"
        ),
        // The live peer is serving these rows. Nothing here will ever collect
        // them, on either path, so nothing here may say it will.
        Some(KeptReason::HostedElsewhere) => format!(
            "  {name}: {rows}, {age}. Another instance hosts this domain over the shared database and is still serving {them}, so {they_are_lower} not this instance's to collect"
        ),
        // A read-only instance collects nothing at all. The skipped line below
        // says the same thing about the run; this says it about the rows,
        // without promising a collection that needs a writable instance.
        Some(KeptReason::ReadOnly) => format!(
            "  {name}: {rows}, {age}. This instance is read-only and collects nothing: {they_stay} until a writable instance sweeps {them}, or until `crystalline doctor --fix` is run against one"
        ),
        // Neither reaches a `doctor` run (both need a grace period, and both
        // doctor routes ask on the on-demand path), but both are honest about
        // a domain that is only waiting.
        Some(KeptReason::Grace) | Some(KeptReason::Unstamped) => {
            format!("  {name}: {rows}, {age}. {they_are} not served any more and will be collected")
        }
        // Filtered out before the render; a line that claims nothing is the
        // right answer if one ever arrives here anyway.
        Some(KeptReason::NoRows) => {
            format!("  {name}: no engram rows left, {age}. There is nothing here to collect")
        }
        // A reason this build does not know. Say only what is true of every
        // kept row: this instance is not serving them and is not collecting
        // them, and name the word so the reader can look it up.
        None => {
            let word = d.kept.as_deref().unwrap_or("no reason given");
            format!(
                "  {name}: {rows}, {age}. {they_are} not served any more, and this instance is not collecting {them} ({word})"
            )
        }
    }
}

/// The domain name section: nothing at all when there is nothing to say.
fn render_names(
    out: &mut String,
    names: Option<&NamesDoctor>,
    case_twins: &[[String; 2]],
    fix: bool,
) {
    use std::fmt::Write as _;
    let mut lines = names.map(|n| name_lines(n, fix)).unwrap_or_default();
    lines.extend(case_twins.iter().map(|[a, b]| case_twin_line(a, b)));
    if lines.is_empty() {
        return;
    }
    let _ = writeln!(out, "domain names:");
    for line in lines {
        let _ = writeln!(out, "  {line}");
    }
}

/// The warning for two registered domains whose names differ only in
/// letter case.
fn case_twin_line(a: &str, b: &str) -> String {
    format!(
        "[warning] '{a}' and '{b}' differ only in letter case, so on a disk that ignores case \
         they share one state folder (kept texts, drafts, origin state); rename one: \
         crystalline domain rename {b} <new name>"
    )
}

/// Every pair of registered domains whose names fold equal (see
/// [`crystalline_core::config::registration::fold_domain_name`]), each pair
/// in registration order. Registration refuses such a pair since 0.27.0;
/// an older install may still hold one, and it keeps working.
fn check_case_twins(cfg: &GlobalConfig) -> Vec<[String; 2]> {
    use crystalline_core::config::registration::fold_domain_name;
    let names: Vec<&String> = cfg.domains.keys().collect();
    let mut pairs = Vec::new();
    for (i, a) in names.iter().enumerate() {
        for b in &names[i + 1..] {
            if fold_domain_name(a) == fold_domain_name(b) {
                pairs.push([a.to_string(), b.to_string()]);
            }
        }
    }
    pairs
}

/// One line per name finding, each naming its next step. Only the
/// local-only spellings line is marked a problem; the rest are warnings and
/// hints.
fn name_lines(names: &NamesDoctor, fix: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(err) = &names.error {
        lines.push(format!("not checked: {err}"));
        return lines;
    }
    for s in &names.shadowed {
        let c = &s.canonical;
        lines.push(format!(
            "domain '{}' says its name is '{c}', but '{c}' is another domain here; links that name '{c}' reach that one. Rename one of them: crystalline domain rename <domain> <new>",
            s.domain
        ));
    }
    for c in &names.conflicts {
        let quoted: Vec<String> = c.claimants.iter().map(|n| format!("'{n}'")).collect();
        let (who, reach) = match quoted.as_slice() {
            [a, b] => (format!("{a} and {b} both"), "neither"),
            [rest @ .., last] => (
                format!("{} and {last} all", rest.join(", ")),
                "none of them",
            ),
            [] => (String::new(), "none of them"),
        };
        lines.push(format!(
            "domains {who} call themselves '{}'; links that name '{}' reach {reach}. Rename one of them",
            c.name, c.name
        ));
    }
    for d in &names.dropped_aliases {
        lines.push(match &d.held_by {
            Some(held_by) => format!(
                "alias '{}' of '{}' is ignored: '{}' already names '{held_by}'",
                d.alias, d.domain, d.alias
            ),
            None => format!(
                "alias '{}' of '{}' is ignored: more than one domain here answers to '{}'",
                d.alias, d.domain, d.alias
            ),
        });
    }
    for a in &names.adoption_pending {
        let why = match &a.reason {
            Some(reason) => reason.clone(),
            None => format!(
                "the next sync tries the rename again; if it keeps failing, the daemon log says why, or run: crystalline domain rename {} {} --local",
                a.domain, a.canonical
            ),
        };
        lines.push(format!(
            "domain '{}' says its name is '{}' but is still called '{}' here: {why}",
            a.domain, a.canonical, a.domain
        ));
    }
    for t in &names.team_without_domain_name {
        lines.push(format!(
            "team domain '{}' declares no domain_name in its MANIFEST, so each colleague may name it differently. Ask the owner to add `domain_name: {}` to the MANIFEST",
            t.domain, t.domain
        ));
    }
    for domain in &names.renames_finished {
        lines.push(format!(
            "finished the rename of domain '{domain}' from its MANIFEST: its links use the new name"
        ));
    }
    for err in &names.rename_fix_errors {
        lines.push(format!("--fix could not finish a MANIFEST rename: {err}"));
    }
    for r in &names.rename_pending {
        lines.push(format!(
            "[problem] domain '{}' was renamed from '{}' to '{}' in its MANIFEST, and its links still use the old name. Rerun with --fix to finish the rename, or keep the links as they are from the banner in Fluid",
            r.domain, r.from, r.to
        ));
    }
    if let Some(fixed) = names.fixed
        && fixed > 0
    {
        lines.push(format!(
            "wrote the domain's name into {} that named a domain by a name only this machine uses",
            plural(fixed as usize, "link", "links")
        ));
    }
    if let Some(err) = &names.fix_error {
        lines.push(format!(
            "could not write the domain's name into the links: {err}"
        ));
    }
    let (drafted, open): (Vec<&LocalSpellingDoctor>, Vec<&LocalSpellingDoctor>) =
        names.local_spellings.iter().partition(|s| s.in_draft);
    if !drafted.is_empty() {
        let total: u64 = drafted.iter().map(|s| s.count).sum();
        lines.push(format!(
            "{} a domain by a name only this machine uses {} fixed in a draft that waits for review",
            plural(total as usize, "link that names", "links that name"),
            if total == 1 { "is" } else { "are" }
        ));
        for s in &drafted {
            lines.push(format!(
                "  {}/{}: {} x '{}', the domain's name is '{}'",
                s.domain, s.path, s.count, s.spelling, s.canonical
            ));
        }
    }
    if !open.is_empty() {
        let total: u64 = open.iter().map(|s| s.count).sum();
        let tail = match (fix, &names.fix_error) {
            (false, _) => "rerun with --fix to write the domain's name instead",
            (true, Some(_)) => "--fix could not write them, see the line above",
            (true, None) => {
                "these files could not be written; check that they can be, then rerun with --fix"
            }
        };
        lines.push(format!(
            "[problem] {total} links name a domain by a name only this machine uses; {tail}"
        ));
        for s in &open {
            lines.push(format!(
                "  {}/{}: {} x '{}', the domain's name is '{}'",
                s.domain, s.path, s.count, s.spelling, s.canonical
            ));
        }
    }
    lines
}

fn render_provision_counts(counts: &BTreeMap<String, usize>) -> String {
    if counts.is_empty() {
        return "no artifacts".to_string();
    }
    counts
        .iter()
        .map(|(kind, n)| format!("{n} {kind}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The device a model load on this configuration would try.
fn probe_device(cfg: &GlobalConfig) -> Option<crystalline_index::device::DeviceReport> {
    crystalline_index::device::set_acceleration_setting(cfg.acceleration_off());
    crystalline_index::device::probe()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every private folder that problems kept is named, after everything
    /// else the merge says, and a merge without one says nothing about it.
    #[test]
    fn each_folder_problems_kept_is_named_at_the_end_of_the_merge() {
        let mut merge = crate::desktop_state::MergeReport {
            folders: vec!["/a/crystalline".into(), "/b/crystalline".into()],
            conflicts: vec!["'notes' is two things".to_string()],
            ..Default::default()
        };
        let mut clean = String::new();
        render_merge(&mut clean, &merge);
        assert!(!clean.contains("was not renamed"), "{clean}");

        merge.kept_for_problems = merge.folders.clone();
        let mut out = String::new();
        render_merge(&mut out, &merge);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[lines.len() - 2..],
            [
                "  the private folder /a/crystalline was not renamed because of the problems above. Solve them, then run the merge again",
                "  the private folder /b/crystalline was not renamed because of the problems above. Solve them, then run the merge again",
            ],
            "{out}"
        );
    }

    #[test]
    fn the_agents_warning_names_them_and_the_remedy() {
        let one = agents_line(&["nightly".to_string()]);
        assert!(
            one.starts_with("[warning] this instance has 1 agent of the loops (nightly)")
                && one.contains("its token opens nothing")
                && one.contains("crystalline config set auth.mcp true"),
            "{one}"
        );
        let two = agents_line(&["nightly".to_string(), "curator".to_string()]);
        assert!(
            two.contains("2 agents of the loops (nightly, curator)")
                && two.contains("their tokens open nothing"),
            "{two}"
        );
        assert!(!two.contains('\u{2014}') && !two.contains('\u{2013}'));
    }

    /// A live token, as `agents list` reads it.
    fn token(
        id: i64,
        expires_at: &str,
        state: crystalline_service::rest::AgentTokenState,
    ) -> crystalline_service::rest::AgentToken {
        crystalline_service::rest::AgentToken {
            id,
            label: String::new(),
            created_at: "2026-08-01T00:00:00Z".into(),
            expires_at: expires_at.into(),
            last_used: None,
            revoked_at: None,
            state,
        }
    }

    fn agent(
        name: &str,
        tokens: Vec<crystalline_service::rest::AgentToken>,
    ) -> crystalline_service::rest::Agent {
        crystalline_service::rest::Agent {
            name: name.into(),
            display: name.into(),
            loops: crystalline_service::rest::AgentLoops::Both,
            created_at: "2026-08-01T00:00:00Z".into(),
            created_by: "cli".into(),
            disabled: false,
            tokens,
        }
    }

    /// Doctor warns about each live agent token that ends within 14 days and
    /// about each agent with no live token, whatever `auth.mcp` says, and
    /// each line names the fix.
    #[test]
    fn doctor_warns_about_agent_tokens_that_end_soon_or_are_missing() {
        use crystalline_service::rest::AgentTokenState::{Expired, Live, Revoked};
        let now = time::parse_rfc3339("2026-11-24T10:00:00Z").unwrap().stamp();
        let agents = [
            agent("nightly", vec![token(3, "2026-12-04T10:00:00Z", Live)]),
            agent(
                "rotated",
                vec![
                    token(5, "2027-02-20T10:00:00Z", Live),
                    token(4, "2026-11-30T10:00:00Z", Live),
                ],
            ),
            agent("fresh", vec![token(6, "2027-02-20T10:00:00Z", Live)]),
            agent(
                "gone",
                vec![
                    token(1, "2026-11-01T10:00:00Z", Expired),
                    token(2, "2027-01-01T10:00:00Z", Revoked),
                ],
            ),
        ];
        let found = agent_token_findings(&agents, now);
        assert_eq!(found.without_token, ["gone"]);
        assert_eq!(found.ending.len(), 2, "{:?}", found.ending);
        // Soonest first: the rotated agent's old token ends in 6 days.
        let nightly = &found.ending[1];
        assert_eq!((nightly.agent.as_str(), nightly.token_id), ("nightly", 3));
        assert_eq!(nightly.expires_in_secs, 10 * 86_400);
        assert!(!nightly.newer_live);
        let line = ending_token_line(nightly);
        assert!(
            line.starts_with(
                "[warning] token 3 of agent 'nightly' ends on 2026-12-04 (in 10 days)"
            ),
            "{line}"
        );
        assert!(line.contains("crystalline agents token nightly"), "{line}");
        assert!(
            line.contains("crystalline agents revoke nightly 3"),
            "{line}"
        );
        let rotated = &found.ending[0];
        assert!(rotated.newer_live, "{rotated:?}");
        let line = ending_token_line(rotated);
        assert!(line.contains("holds a newer token"), "{line}");
        assert!(!line.contains("agents token rotated"), "{line}");
        let line = no_token_line("gone");
        assert!(line.contains("agent 'gone' has no live token"), "{line}");
        assert!(line.contains("crystalline agents token gone"), "{line}");

        let report = DoctorReport {
            agent_tokens_ending: found.ending.clone(),
            agents_without_token: found.without_token.clone(),
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 0, "warnings, not problems");
        let out = render_human(&report);
        assert!(out.contains("agents:"), "{out}");
        assert!(out.contains("token 3 of agent 'nightly'"), "{out}");
        assert!(out.contains("agent 'gone' has no live token"), "{out}");
    }
    use crystalline_core::config::EvolveConfig;
    use crystalline_index::{TursoStore, sync_domain};

    #[test]
    fn doctor_names_the_outage_since() {
        let since = "2026-10-29T08:15:00+00:00";
        let status = |stale: Option<&str>, closed: &[&str]| {
            serde_json::json!({
                "github_access_degraded_since": since,
                "github_access_stale_since": stale,
                "github_access_closed": closed.iter().map(|repo| serde_json::json!({
                    "domain": "kb",
                    "repo": repo,
                    "reason": format!("the GitHub App is not installed on {repo}: install it there or disconnect the domain"),
                })).collect::<Vec<_>>(),
            })
        };
        let mut app = AppDoctor::default();
        note_role_lookup_outage(&mut app, Some(&status(Some(since), &[])));
        assert_eq!(app.role_lookup_degraded_since.as_deref(), Some(since));
        let problem = app.problem.expect("a problem");
        assert!(problem.contains(since), "{problem}");
        assert!(problem.contains("stands for an hour"), "{problem}");

        // An earlier problem is kept, the outage is added to it.
        let mut app = AppDoctor {
            problem: Some("the key does not parse".to_string()),
            ..AppDoctor::default()
        };
        note_role_lookup_outage(&mut app, Some(&status(Some(since), &[])));
        let problem = app.problem.expect("a problem");
        assert!(problem.starts_with("the key does not parse; "), "{problem}");

        // A closed domain is named with its sentence, outage or not.
        let mut app = AppDoctor::default();
        note_role_lookup_outage(&mut app, Some(&status(None, &["acme/kb"])));
        let problem = app.problem.expect("a problem");
        assert!(
            problem.contains(
                "kb: the GitHub App is not installed on acme/kb: install it there or disconnect the domain"
            ),
            "{problem}"
        );
        assert!(!problem.contains("stands for an hour"), "{problem}");
        assert_eq!(app.closed_domains, vec!["kb".to_string()]);
        let mut app = AppDoctor::default();
        note_role_lookup_outage(
            &mut app,
            Some(&serde_json::json!({
                "github_access_degraded_since": null,
                "github_access_closed": [{"domain": "kb", "repo": "acme/kb", "reason": "the GitHub App is not installed on acme/kb: install it there or disconnect the domain"}],
            })),
        );
        assert!(app.problem.expect("a problem").contains("acme/kb"));
        assert_eq!(app.role_lookup_degraded_since, None);

        // GitHub answers, or no daemon answered: nothing to say.
        for status in [
            Some(serde_json::json!({ "github_access_degraded_since": null })),
            None,
        ] {
            let mut app = AppDoctor::default();
            note_role_lookup_outage(&mut app, status.as_ref());
            assert_eq!(app.role_lookup_degraded_since, None);
            assert_eq!(app.problem, None);
        }
    }

    #[test]
    fn doctor_warns_when_the_agent_identity_is_an_admin() {
        let mut app = AppDoctor::default();
        note_role_lookup_outage(
            &mut app,
            Some(&serde_json::json!({ "github_agent_identity_admin": true })),
        );
        let problem = app.problem.expect("a problem");
        assert!(problem.contains("github.agent_identity"), "{problem}");
        let mut app = AppDoctor::default();
        note_role_lookup_outage(
            &mut app,
            Some(&serde_json::json!({ "github_agent_identity_admin": false })),
        );
        assert_eq!(app.problem, None);
    }

    /// A failed keychain read beside the file store, with `marker`.
    fn unreadable(marker: Option<&str>) -> crystalline_remote::AppLookup {
        crystalline_remote::AppLookup {
            store: crystalline_remote::AppStore::file_fallback(Path::new("/nonexistent")),
            credentials: None,
            keychain_failed: Some("no keychain daemon".to_string()),
            marker: marker.map(str::to_string),
        }
    }

    #[test]
    fn an_unreadable_keychain_is_a_doctor_problem_only_behind_a_marker_for_this_host() {
        let api = Some("https://ghe.example.com/api/v3");
        assert!(
            matches!(saved_app_for_doctor(Ok(unreadable(None)), api), Err(None)),
            "no marker: no App section at all"
        );
        assert!(
            matches!(
                saved_app_for_doctor(Ok(unreadable(Some("github.com"))), api),
                Err(None)
            ),
            "a marker for another host is not a problem here"
        );
        match saved_app_for_doctor(Ok(unreadable(Some("GHE.example.com"))), api) {
            Err(Some(doctor)) => {
                assert_eq!(
                    doctor.keychain_unreadable.as_deref(),
                    Some("no keychain daemon")
                );
                let problem = doctor.problem.unwrap();
                assert!(
                    problem.contains("crystalline github app remove"),
                    "{problem}"
                );
            }
            other => panic!("expected a problem, got {other:?}"),
        }
    }

    fn owner(index: &str, config: &str, state_dir: &str) -> crystalline_service::RenameOwner {
        crystalline_service::RenameOwner {
            index: Some(index.to_string()),
            index_key: None,
            config: Some(config.to_string()),
            state_dir: state_dir.to_string(),
        }
    }

    fn pending(owner: crystalline_service::RenameOwner) -> crystalline_service::PendingRename {
        crystalline_service::PendingRename {
            old: "eng".to_string(),
            new: "platform".to_string(),
            local_only: true,
            respell_only: false,
            owner: Some(owner),
            done: Vec::new(),
            remaining: Vec::new(),
        }
    }

    /// A journal recorded against a Postgres url written differently is not
    /// finished by a command pointed at it (only this machine's own index
    /// ever finishes a journal): doctor says to put the url back, then run
    /// the plain command.
    #[test]
    fn a_journal_on_a_postgres_url_written_differently_names_the_url_to_put_back() {
        let here = owner("localhost:5432/kb", "/home/a/config.yaml", "/state");
        let recorded = owner("127.0.0.1:5432/kb", "/home/a/config.yaml", "/state");
        let r = rename_doctor(&pending(recorded), Some(&here));
        assert!(!r.belongs_here);
        assert_eq!(r.restore.len(), 1, "{:?}", r.restore);
        assert!(
            r.restore[0].contains("database.url") && r.restore[0].contains("127.0.0.1:5432/kb"),
            "{:?}",
            r.restore
        );
        assert_eq!(
            r.finish.as_deref(),
            Some("crystalline domain rename eng platform --local")
        );
        let mut out = String::new();
        render_rename(&mut out, &r);
        assert!(!out.contains("--db") && !out.contains("--config"), "{out}");
    }

    /// A journal recorded in another state directory (a moved one) cannot be
    /// put back from here at all: doctor names only --discard-rename.
    #[test]
    fn a_journal_from_a_moved_state_directory_can_only_be_dropped() {
        let here = owner("/new/state/index.db", "/home/a/config.yaml", "/new/state");
        let recorded = owner("/old/state/index.db", "/home/a/config.yaml", "/old/state");
        let r = rename_doctor(&pending(recorded), Some(&here));
        assert!(!r.belongs_here);
        assert!(r.finish.is_none() && r.restore.is_empty(), "{r:?}");
        let mut out = String::new();
        render_rename(&mut out, &r);
        assert!(
            out.contains("--discard-rename") && !out.contains("run:"),
            "{out}"
        );
    }

    /// A skill new in a release newer than the row's version, missing on
    /// disk and never recorded, is "not installed yet" (the next session
    /// start installs it), not removed by the person.
    #[test]
    fn a_skill_new_since_the_row_version_is_pending_not_removed() {
        let set = |since: &'static str| {
            vec![
                install::ManagedSkill {
                    name: "old-skill",
                    content: "x",
                    since: "0.1.0",
                },
                install::ManagedSkill {
                    name: "new-skill",
                    content: "x",
                    since,
                },
            ]
        };
        let row = |version: &str, skills: &[&str]| receipt::InstallRecord {
            harness: "claude-code".to_string(),
            scope: "user".to_string(),
            project_path: None,
            version: version.to_string(),
            parts: receipt::Parts {
                mcp: false,
                hooks: false,
                skills: true,
            },
            skills: skills
                .iter()
                .map(|n| receipt::RecordedSkill {
                    name: n.to_string(),
                    sha256: String::new(),
                })
                .collect(),
            ..Default::default()
        };
        let nothing_on_disk = |_: &str| false;
        // Both missing, the row older than the new skill: only the new one
        // is pending; the old one is the person's removal.
        let pending = pending_new_skills(
            &set("0.22.1"),
            Some(&row("0.22.0", &["crystalline-capture"])),
            nothing_on_disk,
        );
        assert_eq!(pending, ["new-skill"]);
        // Already on disk, or already recorded: nothing pending.
        assert!(
            pending_new_skills(&set("0.22.1"), Some(&row("0.22.0", &[])), |n| n
                == "new-skill")
            .is_empty()
        );
        assert!(
            pending_new_skills(
                &set("0.22.1"),
                Some(&row("0.22.0", &["new-skill"])),
                nothing_on_disk
            )
            .is_empty()
        );
        // The row is as new as the skill, has no version that parses, is
        // covered or does not exist: nothing pending.
        assert!(
            pending_new_skills(&set("0.22.1"), Some(&row("0.22.1", &[])), nothing_on_disk)
                .is_empty()
        );
        assert!(
            pending_new_skills(&set("0.22.1"), Some(&row("unknown", &[])), nothing_on_disk)
                .is_empty()
        );
        assert!(
            pending_new_skills(
                &set("0.22.1"),
                Some(&row("0.22.0", &["covered:claude-code"])),
                nothing_on_disk
            )
            .is_empty()
        );
        assert!(pending_new_skills(&set("0.22.1"), None, nothing_on_disk).is_empty());
        // A row installed with --skip-skills is never promised an install.
        let mut skipped = row("0.22.0", &[]);
        skipped.parts.skills = false;
        assert!(pending_new_skills(&set("0.22.1"), Some(&skipped), nothing_on_disk).is_empty());
        // A hand-over seed marks a covered row as well.
        assert!(
            pending_new_skills(
                &set("0.22.1"),
                Some(&row("0.22.0", &["covered-seed:crystalline-capture"])),
                nothing_on_disk
            )
            .is_empty()
        );
    }

    /// A minimal harness fixture: only the fields [`hook_lines`] reads are
    /// worth setting, everything else keeps its `Default`.
    fn harness(
        name: &str,
        session_start_hook: bool,
        stop_hook: bool,
        prompt_hook: Option<bool>,
    ) -> HarnessDoctor {
        HarnessDoctor {
            name: name.to_string(),
            session_start_hook,
            stop_hook,
            prompt_hook,
            ..Default::default()
        }
    }

    /// The "partial setup" line fires whenever some but not all of a
    /// harness's applicable hooks are present, across all three hooks now -
    /// and Copilot's `UserPromptSubmit` hook, permanently inert rather than
    /// merely not-yet-installed, never enters that count: a Copilot entry
    /// with the prompt hook missing (or present) alongside two present hooks
    /// must never read as a partial setup, while the same shape for Claude
    /// Code or Codex must.
    #[test]
    fn partial_setup_fires_across_three_hooks_and_not_for_copilot_missing_a_prompt_hook() {
        // Claude Code: all three present, no partial-setup line.
        let complete = harness("claude-code", true, true, Some(true));
        assert!(!hook_lines(&complete).contains("partial setup"));

        // Claude Code: the prompt hook alone is missing - a partial setup.
        let missing_prompt = harness("claude-code", true, true, Some(false));
        let lines = hook_lines(&missing_prompt);
        assert!(lines.contains("UserPromptSubmit hook: absent"));
        assert!(
            lines.contains("partial setup - run: crystalline install claude-code"),
            "{lines}"
        );

        // Codex: the SessionStart hook alone is missing - still a partial
        // setup, the prompt hook counts toward the total for a non-Copilot
        // harness.
        let missing_session_start = harness("codex", false, true, Some(true));
        assert!(hook_lines(&missing_session_start).contains("partial setup"));

        // Copilot with both real hooks but no prompt hook: the inert note
        // still prints on the absent line too (a hand-deleted entry is
        // exactly as inert as a present one), and it is still not a partial
        // setup, since Copilot's prompt hook never enters the count.
        let copilot_no_prompt = harness("copilot", true, true, Some(false));
        let lines = hook_lines(&copilot_no_prompt);
        assert!(
            lines.contains(
                "UserPromptSubmit hook: absent (Copilot does not honour a config-file prompt hook's output today)"
            ),
            "{lines}"
        );
        assert!(!lines.contains("partial setup"), "{lines}");

        // Copilot with the prompt hook present carries the inert note and
        // still never trips partial setup.
        let copilot_with_prompt = harness("copilot", true, true, Some(true));
        let lines = hook_lines(&copilot_with_prompt);
        assert!(
            lines.contains(
                "UserPromptSubmit hook: present (Copilot does not honour a config-file prompt hook's output today)"
            ),
            "{lines}"
        );
        assert!(!lines.contains("partial setup"), "{lines}");

        // Copilot missing one of its two counted hooks is still a partial
        // setup, whatever its prompt hook says.
        let copilot_missing_stop = harness("copilot", true, false, Some(true));
        assert!(hook_lines(&copilot_missing_stop).contains("partial setup"));
    }

    /// Claude Code's `SubagentStart` hook is counted in the partial-setup
    /// hint: an install from before 0.34.0 that the reconcile has not yet
    /// refreshed reads as partial, a complete one does not.
    #[test]
    fn a_missing_subagent_start_hook_is_a_partial_claude_code_setup() {
        let mut missing = harness("claude-code", true, true, Some(true));
        missing.subagent_start_hook = Some(false);
        let lines = hook_lines(&missing);
        assert!(lines.contains("SubagentStart hook: absent"), "{lines}");
        assert!(
            lines.contains("partial setup - run: crystalline install claude-code"),
            "{lines}"
        );

        let mut complete = harness("claude-code", true, true, Some(true));
        complete.subagent_start_hook = Some(true);
        let lines = hook_lines(&complete);
        assert!(lines.contains("SubagentStart hook: present"), "{lines}");
        assert!(!lines.contains("partial setup"), "{lines}");

        // Codex has no SubagentStart hook to count, so no line either.
        let codex = harness("codex", true, true, Some(true));
        assert!(!hook_lines(&codex).contains("SubagentStart"));
    }

    /// A profile harness has a session hook only: no Stop or prompt line, and
    /// "partial setup" fires when the MCP entry, the hook or the pointer file
    /// is missing while another part is present.
    #[test]
    fn a_profile_harness_prints_only_the_session_hook_and_judges_its_parts() {
        let mut cursor = harness("cursor", true, false, None);
        cursor.mcp_entry = Some("up-to-date".to_string());
        let lines = hook_lines(&cursor);
        assert!(lines.contains("SessionStart hook: present"), "{lines}");
        assert!(!lines.contains("Stop hook"), "{lines}");
        assert!(!lines.contains("UserPromptSubmit"), "{lines}");
        assert!(!lines.contains("partial setup"), "{lines}");

        cursor.mcp_entry = Some("missing".to_string());
        assert!(hook_lines(&cursor).contains("partial setup - run: crystalline install cursor"));

        // Kiro: the owned pointer file counts, Gemini has none to count.
        let mut kiro = harness("kiro", true, false, None);
        kiro.mcp_entry = Some("up-to-date".to_string());
        kiro.pointer_present = Some(false);
        assert!(hook_lines(&kiro).contains("partial setup"));
        kiro.pointer_present = Some(true);
        assert!(!hook_lines(&kiro).contains("partial setup"));
        let mut gemini = harness("gemini", true, false, None);
        gemini.mcp_entry = Some("up-to-date".to_string());
        assert!(!hook_lines(&gemini).contains("partial setup"));
        gemini.session_start_hook = false;
        assert!(hook_lines(&gemini).contains("partial setup"));

        // Nothing present at all is "not installed", not partial.
        let none = harness("qwen", false, false, None);
        assert!(!hook_lines(&none).contains("partial setup"));
    }

    /// Sync a temp file domain holding a MANIFEST (whose tail is `manifest_tail`,
    /// so a test can add a `## Tag Aliases` section) plus two engrams whose tags
    /// are a near-duplicate pair, then return its doctor tag diagnostics.
    async fn tags_doctor_over(manifest_tail: &str) -> TagsDoctor {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("MANIFEST.md"),
            format!(
                "---\ntype: manifest\ntitle: KB\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# KB\n\n## Scope\n\n- kb\n\n## When to Use\n\n- routing\n{manifest_tail}"
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("a.md"),
            "---\ntype: engram\ntitle: A\npermalink: a\ntags:\n  - colours\nstatus: current\nrecorded_at: 2026-01-01\n---\n\nbody a\n",
        )
        .unwrap();
        std::fs::write(
            root.join("b.md"),
            "---\ntype: engram\ntitle: B\npermalink: b\ntags:\n  - colour\nstatus: current\nrecorded_at: 2026-01-01\n---\n\nbody b\n",
        )
        .unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        sync_domain(&store, "kb", root).await.unwrap();
        let store_ref: &dyn Store = &store;
        let mut cfg = GlobalConfig::default();
        cfg.domains
            .insert("kb".to_string(), DomainEntry::file(root.to_path_buf()));
        check_tags(Some(store_ref), &cfg).await.unwrap().unwrap()
    }

    /// The tag check's advice points the reader at `crystalline tags merge`,
    /// and that verb will not touch a domain this instance has no registration
    /// for - so a cluster drawn from one is advice that cannot be taken.
    #[tokio::test]
    async fn an_unregistered_domains_tags_are_not_advised_on() {
        fn engram(tag: &str) -> String {
            format!(
                "---\ntype: engram\ntitle: {tag}\npermalink: {tag}\ntags:\n  - {tag}\nstatus: current\nrecorded_at: 2026-01-01\n---\n\nbody\n"
            )
        }
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("kept");
        let orphan = dir.path().join("orphan");
        for (root, pair) in [
            (&kept, ["colours", "colour"]),
            (&orphan, ["flavours", "flavour"]),
        ] {
            std::fs::create_dir_all(root).unwrap();
            for tag in pair {
                std::fs::write(root.join(format!("{tag}.md")), engram(tag)).unwrap();
            }
        }
        let store = TursoStore::open_in_memory().await.unwrap();
        sync_domain(&store, "kept", &kept).await.unwrap();
        sync_domain(&store, "orphan", &orphan).await.unwrap();
        let mut cfg = GlobalConfig::default();
        cfg.domains
            .insert("kept".to_string(), DomainEntry::file(kept.clone()));

        let store_ref: &dyn Store = &store;
        let doctor = check_tags(Some(store_ref), &cfg).await.unwrap().unwrap();
        assert!(
            doctor
                .clusters
                .iter()
                .any(|c| c.tags.contains(&"colours".to_string())),
            "the registered domain's tag drift is still reported: {:?}",
            doctor.clusters
        );
        assert!(
            !doctor
                .clusters
                .iter()
                .any(|c| c.tags.iter().any(|t| t.starts_with("flavour"))),
            "the unregistered domain's is not: {:?}",
            doctor.clusters
        );
    }

    #[tokio::test]
    async fn near_duplicate_tags_cluster_without_an_alias() {
        let doctor = tags_doctor_over("").await;
        assert!(
            doctor.clusters.iter().any(|c| {
                c.tags.contains(&"colours".to_string()) && c.tags.contains(&"colour".to_string())
            }),
            "colours and colour cluster when no alias explains them: {:?}",
            doctor.clusters
        );
    }

    /// One file domain with `orphans` recorded and nothing else wrong, read
    /// through `index`.
    fn report_with_orphans(index: IndexAccess, orphans: &[&str]) -> DoctorReport {
        DoctorReport {
            index,
            domains: vec![DomainDoctor {
                name: "eng".to_string(),
                kind: "file".to_string(),
                path: "/kb/eng".to_string(),
                index_checked: true,
                path_exists: true,
                manifest_present: true,
                orphans: orphans.iter().map(|p| p.to_string()).collect(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// The host line names the host by its label; a report with no label
    /// (an older daemon's answer) names the instance id.
    #[test]
    fn the_host_line_names_the_label_else_the_id() {
        let mut report = report_with_orphans(IndexAccess::default(), &[]);
        report.domains[0].host_instance_id = Some("3f2a-alpha".to_string());
        report.domains[0].host_label = Some("build-box (3f2a)".to_string());
        report.domains[0].host_heartbeat_at = Some("2026-10-16T10:00:00+00:00".to_string());
        let out = render_human(&report);
        assert!(
            out.contains("  hosted by build-box (3f2a) (last heartbeat 2026-10-16T10:00:00+00:00)"),
            "{out}"
        );
        report.domains[0].host_label = None;
        let out = render_human(&report);
        assert!(
            out.contains("  hosted by 3f2a-alpha (last heartbeat"),
            "{out}"
        );
    }

    /// Reflection pages a reflect run missed are warnings with their domain
    /// and since when, never a counted problem; the daemon's answer is read for the
    /// domains this run checks only, and a page open in an editor says it
    /// waits for the room.
    #[test]
    fn overdue_pages_warn_with_their_domain_and_since_when() {
        let answer = serde_json::json!({ "pages": [
            { "domain": "eng", "path": "guides/week.md", "freshness": "1d",
              "last_checked_secs": 51 * 3600, "missed_secs": 3 * 3600, "waiting": false },
            { "domain": "ops", "path": "a.md", "freshness": "1h",
              "last_checked_secs": 3 * 86_400, "missed_secs": 2 * 86_400, "waiting": true },
        ]});
        let all = overdue_from(&answer, None);
        assert_eq!(all.len(), 2);
        let eng = overdue_from(&answer, Some(&["eng".to_string()]));
        assert_eq!(eng.len(), 1);
        assert_eq!(eng[0].path, "guides/week.md");
        let report = DoctorReport {
            reflection_overdue: all,
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 0);
        let out = render_human(&report);
        assert!(
            out.contains(
                "[warning] eng: guides/week.md was left by a reflect run that ended 3h ago (freshness 1d, last checked 2d ago)"
            ),
            "{out}"
        );
        assert!(
            out.contains("ops: a.md was left by a reflect run that ended 2d ago (freshness 1h, last checked 3d ago); open in the editor, it waits for the room"),
            "{out}"
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["reflection_overdue"][0]["missed_secs"], 3 * 3600);
        let none = serde_json::to_value(DoctorReport::default()).unwrap();
        assert!(none.get("reflection_overdue").is_none(), "{none}");
    }

    /// A `--domain` run lists that domain's kept texts only; one kept more
    /// than 30 days before `now` is stale and rendered as a warning; none of
    /// them is a problem.
    #[test]
    fn kept_texts_follow_the_domain_filter_and_old_ones_warn() {
        use crystalline_core::kept::{self, KeptKind};
        let dir = tempfile::tempdir().unwrap();
        let now = time::now();
        kept::write(
            dir.path(),
            "eng",
            None,
            KeptKind::Reflection,
            "a.md",
            now,
            "x",
        )
        .unwrap();
        kept::write(
            dir.path(),
            "ops",
            None,
            KeptKind::Engram,
            "b.md",
            now - time::days(31),
            "y",
        )
        .unwrap();
        let all = check_kept(kept::scan(dir.path()), None, now);
        assert_eq!(
            all.iter()
                .map(|k| (k.domain.as_str(), k.stale))
                .collect::<Vec<_>>(),
            vec![("ops", true), ("eng", false)]
        );
        let eng = check_kept(kept::scan(dir.path()), Some("eng"), now);
        assert_eq!(eng.len(), 1);
        assert_eq!(eng[0].path, "a.md");
        let report = DoctorReport {
            kept: all,
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 0);
        let out = render_human(&report);
        assert!(
            out.contains("[warning]") && out.contains("ops engram b.md"),
            "{out}"
        );
        assert!(out.contains("eng reflection a.md"), "{out}");
    }

    /// A mismatch the daemon's facts show is a warning in the service
    /// section, never a problem, so doctor's exit code is unchanged.
    #[test]
    fn a_config_mismatch_is_a_warning_in_the_service_section() {
        let mismatch = crystalline_service::shaping::ConfigMismatch {
            variable: Some("CRYSTALLINE_SERVICE_HTTP".to_string()),
            daemon: "no HTTP endpoint".to_string(),
            here: "127.0.0.1:7499".to_string(),
        };
        let report = DoctorReport {
            service: ServiceDoctor {
                config_mismatch: vec![mismatch.clone()],
                ..ServiceDoctor::default()
            },
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains(&format!("  [warning] {}\n", mismatch.line())),
            "{out}"
        );
        assert!(
            !out.contains("service:\n  ok\n"),
            "a section with a warning does not say ok: {out}"
        );
        assert_eq!(report.remaining_problems(), 0);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["service"]["config_mismatch"][0]["variable"],
            "CRYSTALLINE_SERVICE_HTTP"
        );
        let clean = serde_json::to_value(DoctorReport::default()).unwrap();
        assert!(clean["service"].get("config_mismatch").is_none(), "{clean}");
    }

    /// Another config file explains the domains below it, so it stands
    /// above them, and only there.
    #[test]
    fn another_config_file_stands_once_above_the_domains() {
        let mismatch = crystalline_service::shaping::ConfigMismatch {
            variable: None,
            daemon: "/b/config.yaml".to_string(),
            here: "/a/config.yaml".to_string(),
        };
        let mut report = report_with_orphans(IndexAccess::Daemon, &[]);
        report.service.config_mismatch = vec![mismatch.clone()];
        let out = render_human(&report);
        let line = format!("config file:\n  [warning] {}\n", mismatch.line());
        assert_eq!(out.matches(&mismatch.line()).count(), 1, "{out}");
        let at = out.find(&line).unwrap_or_else(|| panic!("{out}"));
        assert!(at < out.find("eng (/kb/eng)").unwrap(), "{out}");
        assert_eq!(report.remaining_problems(), 0, "a warning, as before");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["service"]["config_mismatch"][0]["variable"],
            serde_json::Value::Null
        );
    }

    /// A file domain missing from the daemon's stamps is not served, which
    /// is another finding than files that wait for a sync: a sync through
    /// that daemon cannot help. A broken file is still named, and a repaired
    /// one sends nobody to that sync either.
    #[tokio::test]
    async fn a_file_domain_the_daemon_does_not_serve_is_a_problem_without_a_sync_line() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("MANIFEST.md"),
            "---\ntitle: kb\ntype: manifest\nstatus: stable\n---\n# kb\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("bad.md"),
            "---\ntype: engram\ntitle: \"Bad\nstatus: current\n---\n\nBody.\n",
        )
        .unwrap();
        let entry = DomainEntry::file(dir.path());
        let served = check_domain(
            "kb",
            &entry,
            None,
            DaemonStamps::Served(HashMap::new()),
            None,
            false,
            false,
        )
        .await
        .unwrap();
        assert!(!served.unknown_to_daemon);
        assert_eq!(served.unindexed, ["MANIFEST.md"]);

        let mut d = check_domain(
            "kb",
            &entry,
            None,
            DaemonStamps::NotServed,
            None,
            false,
            false,
        )
        .await
        .unwrap();
        assert!(d.unknown_to_daemon);
        assert!(!d.index_checked);
        assert!(d.unindexed.is_empty(), "{:?}", d.unindexed);
        assert_eq!(d.unsyncable.len(), 1, "{:?}", d.unsyncable);
        d.unsyncable.clear();
        d.duplicate_keys.push(DuplicateKeyFile {
            path: "twice.md".to_string(),
            keys: crystalline_core::frontmatter::duplicate_keys("---\ntitle: a\ntitle: a\n---\n"),
            fixable: true,
            fixed: true,
            not_fixed: None,
        });
        let report = DoctorReport {
            index: IndexAccess::Daemon,
            domains: vec![d],
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains("  [problem] the running daemon does not serve this domain"),
            "{out}"
        );
        assert!(!out.contains("crystalline sync"), "{out}");
        let domain = out.split("service:").next().unwrap();
        assert!(!domain.contains("  ok\n"), "{out}");
        assert_eq!(report.remaining_problems(), 1, "{out}");
        assert_eq!(
            serde_json::to_value(&report).unwrap()["domains"][0]["unknown_to_daemon"],
            serde_json::json!(true)
        );
    }

    /// Inside Claude Desktop both sides can show the same config path, so the
    /// line names the private copy and the merge, not `crystalline status`.
    #[test]
    fn an_unserved_domain_of_the_private_copy_points_to_the_merge() {
        let mut report = report_with_orphans(IndexAccess::Daemon, &[]);
        report.domains[0].unknown_to_daemon = true;
        report.domains[0].in_private_copy = true;
        let out = render_human(&report);
        assert!(
            out.contains("  [problem] the running daemon does not serve this domain: Claude Desktop's private copy of the config file registers it. Nothing is lost: Crystalline deletes neither the private copy nor the files of the domain. To add it to this machine's own state, quit Claude Desktop and run `crystalline doctor --fix --merge-desktop-state` in a terminal outside Claude Desktop.\n"),
            "{out}"
        );
        assert!(!out.contains("`crystalline status` shows"), "{out}");
    }

    /// The daemon's stamps cover file domains only, so a virtual domain is
    /// never in them and that says nothing about it.
    #[tokio::test]
    async fn a_virtual_domain_missing_from_the_daemons_stamps_is_fine() {
        let d = check_domain(
            "facts",
            &DomainEntry::virtual_domain(),
            None,
            DaemonStamps::NotServed,
            None,
            false,
            false,
        )
        .await
        .unwrap();
        assert!(!d.unknown_to_daemon);
        let report = DoctorReport {
            index: IndexAccess::Daemon,
            domains: vec![d],
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 0);
        assert!(!render_human(&report).contains("does not serve"));
    }

    /// A rebuild marker that outlived the run that set it: the finding names
    /// the instant and the command that finishes it, says plainly that the
    /// rows are still there, counts toward the exit code, and puts the caveat
    /// on the embedding coverage figure rather than letting it go out bare -
    /// the number read as normal mid-rebuild is the incident this exists for.
    #[test]
    fn an_unfinished_rebuild_is_a_problem_that_qualifies_the_coverage_figure() {
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.domains[0].rebuild_started = Some("2026-09-14T09:00:00Z".to_string());
        report.domains[0].rebuild_kind = Some("full".to_string());
        report.embeddings = Some(serde_json::json!({
            "embedded_with_configured_model": 768,
            "total_chunks": 23598,
            "configured_model": "m",
            "stale_chunks": 0,
        }));

        let out = render_human(&report);
        assert!(
            out.contains(
                "[problem] a full rebuild started 2026-09-14T09:00:00Z has not finished; this domain's rows are the ones from before it. Run: crystalline reindex --full"
            ),
            "{out}"
        );
        assert!(
            out.contains("counted while an unfinished rebuild of eng stands"),
            "the coverage figure never goes out bare while a rebuild is unfinished: {out}"
        );
        assert_eq!(
            report.remaining_problems(),
            1,
            "an unfinished rebuild is one problem, so doctor exits non-zero"
        );

        // A wipe is the opposite verb: it destroyed the rows and every
        // embedding before it started, so neither sentence may reassure.
        report.domains[0].rebuild_kind = Some("wipe".to_string());
        let wiped = render_human(&report);
        assert!(
            wiped.contains(
                "[problem] a wipe started 2026-09-14T09:00:00Z has not finished; this domain's rows and every embedding it had were destroyed before it began. Run: crystalline reindex --full"
            ),
            "{wiped}"
        );
        assert!(
            !wiped.contains("nothing was destroyed") && !wiped.contains("the ones from before it"),
            "the coverage caveat says the figure is what has been re-embedded since: {wiped}"
        );
        // A marker a binary older than the kind column stamped says what is
        // known and claims nothing about the rows either way.
        report.domains[0].rebuild_kind = None;
        let unknown = render_human(&report);
        assert!(
            unknown.contains(
                "[problem] a rebuild started 2026-09-14T09:00:00Z has not finished. Run: crystalline reindex --full"
            ),
            "{unknown}"
        );

        // Cleared, it is neither a finding nor a caveat.
        report.domains[0].rebuild_started = None;
        let clean = render_human(&report);
        assert!(!clean.contains("has not finished"), "{clean}");
        assert!(!clean.contains("unfinished rebuild"), "{clean}");
        assert_eq!(report.remaining_problems(), 0);
    }

    /// Doctor names the repo and size behind the configured model id, and
    /// lists what else is sitting in the model cache so a person can see the
    /// old weights before the next daemon start removes them.
    #[test]
    fn the_embeddings_section_names_the_repo_and_the_cached_models() {
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.embeddings = Some(serde_json::json!({
            "embedded_with_configured_model": 23598,
            "total_chunks": 23598,
            "configured_model": "granite-embedding-97m-multilingual-r2",
            "configured_repo": "ibm-granite/granite-embedding-97m-multilingual-r2",
            "configured_model_bytes": 220_206_187u64,
            "stale_chunks": 0,
            "cached_models": [
                { "repo": "BAAI/bge-small-en-v1.5", "bytes": 133_169_152u64, "stale": true },
                { "repo": "ibm-granite/granite-embedding-97m-multilingual-r2", "bytes": 220_206_187u64, "stale": false },
            ],
        }));

        let out = render_human(&report);
        assert!(
            out.contains("ibm-granite/granite-embedding-97m-multilingual-r2"),
            "{out}"
        );
        assert!(
            out.contains("220 MB"),
            "the configured model's size is beside its id: {out}"
        );
        assert!(out.contains("cached models:"), "{out}");
        assert!(
            out.contains("BAAI/bge-small-en-v1.5 133 MB [stale]"),
            "a cached model the config does not use is marked: {out}"
        );
        assert!(
            !out.contains("ibm-granite/granite-embedding-97m-multilingual-r2 220 MB [stale]"),
            "the model in use is not marked stale: {out}"
        );
    }

    /// The probed device is one line under the embeddings, whichever way the
    /// index was read, and a remote provider (no probe) prints none.
    #[test]
    fn the_embedding_device_is_a_line_under_the_embeddings() {
        for (index, device) in [
            (IndexAccess::Daemon, "metal"),
            (IndexAccess::Absent, "cpu (off by CRYSTALLINE_ACCELERATION)"),
            (
                IndexAccess::Direct,
                "cpu (fallback: no usable Metal device: none)",
            ),
        ] {
            let report = DoctorReport {
                index,
                embedding_device: Some(device.to_string()),
                ..DoctorReport::default()
            };
            let out = render_human(&report);
            assert!(out.contains(&format!("\n  device: {device}\n")), "{out}");
        }
        let remote = render_human(&DoctorReport::default());
        assert!(!remote.contains("device:"), "{remote}");
    }

    /// What doctor says about the add-on stands under the device and counts
    /// as no problem, so the exit code stays.
    #[test]
    fn the_add_ons_lines_stand_under_the_device_and_are_no_problem() {
        let report = DoctorReport {
            embedding_device: Some("cpu".to_string()),
            gpu_addon: Some(crate::gpu::doctor::GpuDoctor {
                warnings: vec!["one".to_string()],
                hint: Some("two".to_string()),
            }),
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains("\n  device: cpu\n  [warning] one\n  [hint] two\n"),
            "{out}"
        );
        assert_eq!(report.remaining_problems(), 0);
        let without = serde_json::to_value(DoctorReport::default()).unwrap();
        assert!(without.get("gpu_addon").is_none(), "{without}");
    }

    /// The update section names the install method and whether this is an
    /// official build, then the update check, and is never a problem.
    #[test]
    fn doctor_names_method_and_official_build() {
        use crystalline_core::update::{CheckState, InstallMethod, OffReason, UpdateFacts};
        let facts = UpdateFacts {
            method: InstallMethod::Homebrew,
            official: true,
            refusal: None,
            check: CheckState::Off(OffReason::NotTurnedOn),
            cache: None,
        };
        let current = crystalline_core::version::Precedence::parse("0.34.0").unwrap();
        let lines = crate::update::report_lines(&facts, &current, time::now(), 24, None);
        let report = DoctorReport {
            update: Some(UpdateDoctor { facts, lines }),
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains(
                "update:\n  install: homebrew, official build\n  update check off (not turned on)\n"
            ),
            "{out}"
        );
        assert_eq!(report.remaining_problems(), 0);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["update"]["method"], "homebrew");
        assert_eq!(json["update"]["official"], true);
        assert_eq!(json["update"]["check"], "off: not turned on");
    }

    /// A start on an older cached snapshot is a warning line under the
    /// embeddings, naming the commit in use and the pinned one, and never a
    /// problem: the exit code stays 0.
    #[test]
    fn an_older_model_snapshot_is_a_warning_and_not_a_problem() {
        let granite = local_model("granite-embedding-97m-multilingual-r2").unwrap();
        let older = "1111111111111111111111111111111111111111";
        let tmp = tempfile::tempdir().unwrap();
        assert!(model_snapshot_summary(tmp.path(), granite).is_none());
        let snap = tmp
            .path()
            .join(granite.cache_dir_name())
            .join("snapshots")
            .join(older);
        std::fs::create_dir_all(&snap).unwrap();
        for file in granite.files {
            std::fs::write(snap.join(file), b"x").unwrap();
        }
        let summary = model_snapshot_summary(tmp.path(), granite).unwrap();

        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.embeddings = Some(serde_json::json!({
            "embedded_with_configured_model": 10,
            "total_chunks": 10,
            "configured_model": granite.id,
            "configured_repo": granite.repo,
            "configured_model_bytes": 100u64,
            "stale_chunks": 0,
            "model_snapshot": summary,
            "cached_models": [],
        }));
        let out = render_human(&report);
        assert!(
            out.contains("warning: the model runs on cached commit"),
            "{out}"
        );
        assert!(out.contains(older), "{out}");
        assert!(out.contains(granite.revision), "{out}");
        assert!(
            out.contains("once it is downloaded, the next start uses it"),
            "{out}"
        );
        assert!(out.contains("crystalline model download"), "{out}");
        assert_eq!(report.remaining_problems(), 0);
        assert!(out.contains("0 problems remaining"), "{out}");

        // The pinned commit cached with other weights: still a warning only.
        let pinned = tmp
            .path()
            .join(granite.cache_dir_name())
            .join("snapshots")
            .join(granite.revision);
        std::fs::create_dir_all(&pinned).unwrap();
        for file in granite.files {
            std::fs::write(pinned.join(file), b"other").unwrap();
        }
        let summary = model_snapshot_summary(tmp.path(), granite).unwrap();
        assert_eq!(summary["pinned_differs"], serde_json::Value::Bool(true));
        report.embeddings.as_mut().unwrap()["model_snapshot"] = summary;
        let out = render_human(&report);
        assert!(out.contains("re-embedded"), "{out}");
        assert_eq!(report.remaining_problems(), 0);

        // Once the pinned commit has the same content, it is the start's
        // choice and the warning is gone.
        for file in granite.files {
            std::fs::write(pinned.join(file), b"x").unwrap();
        }
        assert!(model_snapshot_summary(tmp.path(), granite).is_none());
    }

    /// Where the daemon runs, in full, and the warning when it cannot leave
    /// its job. A warning only: nothing on
    /// this side can fix a job that forbids breakaway, so it never counts
    /// toward the exit code. The Claude Desktop extension's daemon is inside
    /// on purpose and gets the facts without the warning.
    #[test]
    fn doctor_shows_where_the_daemon_runs_and_warns_about_a_job_it_cannot_leave() {
        use crystalline_service::runs_in::RunsIn;
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.service.runs_in = Some(RunsIn {
            working_dir: Some(r"C:\Users\a\AppData\Roaming\crystalline".to_string()),
            in_job: Some(true),
            job_allows_breakaway: Some(false),
            package: None,
            breakaway_refused: true,
            exits_when_idle: false,
            from_task: false,
        });

        let out = render_human(&report);
        assert!(
            out.contains(r"daemon working directory: C:\Users\a\AppData\Roaming\crystalline"),
            "{out}"
        );
        assert!(
            out.contains("daemon job: yes, breakaway not allowed, refused at start"),
            "{out}"
        );
        assert!(out.contains("daemon package identity: none"), "{out}");
        assert!(
            out.contains("[warning] the daemon runs inside a job it cannot leave"),
            "{out}"
        );
        assert!(
            !service_section(&out).contains("  ok\n"),
            "a section with a warning does not say ok: {out}"
        );
        assert_eq!(
            report.remaining_problems(),
            0,
            "a warning, never a problem: doctor still exits 0"
        );

        report.service.runs_in.as_mut().unwrap().exits_when_idle = true;
        let extension = render_human(&report);
        assert!(
            !extension.contains("[warning] the daemon runs inside"),
            "{extension}"
        );
        assert!(extension.contains("on purpose"), "{extension}");
        assert!(
            service_section(&extension).contains("  ok\n"),
            "facts alone leave the section ok: {extension}"
        );

        report.service.runs_in = None;
        let none = render_human(&report);
        assert!(
            !none.contains("daemon working directory"),
            "no record, no lines: {none}"
        );
    }

    /// The `service:` section of a human report: its header and every
    /// indented line after it.
    fn service_section(out: &str) -> String {
        let mut section = String::new();
        let mut inside = false;
        for line in out.lines() {
            if line == "service:" {
                inside = true;
            } else if inside && !line.starts_with("  ") {
                break;
            }
            if inside {
                section.push_str(line);
                section.push('\n');
            }
        }
        section
    }

    /// `--fix` dislodged a wedged daemon: the facts of its record describe a
    /// process that is gone, so doctor does not print them or warn about it.
    #[test]
    fn a_dislodged_daemon_leaves_no_facts_behind() {
        use crystalline_service::runs_in::RunsIn;
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.service.daemon_unresponsive = true;
        report.service.runs_in = Some(RunsIn {
            working_dir: Some(r"C:\Users\a\AppData\Roaming\crystalline".to_string()),
            in_job: Some(true),
            job_allows_breakaway: Some(false),
            ..RunsIn::default()
        });

        report.service.mark_dislodged();
        assert!(report.service.daemon_dislodged);
        let out = render_human(&report);
        assert!(out.contains("dislodged an unresponsive daemon"), "{out}");
        assert!(!out.contains("daemon working directory"), "{out}");
        assert!(!out.contains("[warning]"), "{out}");
    }

    /// The pre-existing shape, with none of the new keys, still renders: the
    /// report comes from a daemon that may be older than this binary.
    #[test]
    fn an_embeddings_section_without_the_new_keys_still_renders() {
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.embeddings = Some(serde_json::json!({
            "embedded_with_configured_model": 10,
            "total_chunks": 20,
            "configured_model": "m",
            "stale_chunks": 0,
        }));
        let out = render_human(&report);
        assert!(out.contains("10/20 chunks embedded with 'm'"), "{out}");
        assert!(!out.contains("cached models:"), "{out}");
    }

    /// The embeddings line names reflection chunks only while there are any,
    /// so a report without a Reflection reads as it always did.
    #[test]
    fn the_embeddings_line_names_reflection_chunks_only_when_there_are_some() {
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.embeddings = Some(serde_json::json!({
            "embedded_with_configured_model": 10,
            "total_chunks": 20,
            "configured_model": "m",
            "stale_chunks": 0,
        }));
        let without = render_human(&report);
        assert!(!without.contains("reflection chunk"), "{without}");
        report.embeddings = Some(serde_json::json!({
            "embedded_with_configured_model": 10,
            "total_chunks": 20,
            "configured_model": "m",
            "stale_chunks": 0,
            "reflection_chunks": 3,
            "reflection_embedded": 1,
        }));
        let with = render_human(&report);
        assert!(
            with.contains(
                "(0 stale chunks from a different model), 3 reflection chunks (1 embedded)\n"
            ),
            "{with}"
        );
    }

    /// Over a daemon the doctor reads the index through a read verb, so
    /// `--fix` cannot delete an orphan row however it is spelled. The finding
    /// is still reported, with what removing it actually takes, rather than
    /// pointing at a flag that would silently do nothing.
    #[test]
    fn an_orphan_found_over_a_daemon_says_what_removing_it_takes() {
        let daemon = render_human(&report_with_orphans(IndexAccess::Daemon, &["gone.md"]));
        assert!(
            daemon.contains("[problem] 1 orphan row (file missing on disk): gone.md."),
            "{daemon}"
        );
        assert!(
            daemon.contains(
                "The running daemon owns the index, so removing the row needs it stopped: run `crystalline ctl shutdown`, then `crystalline doctor --fix`"
            ),
            "{daemon}"
        );
        assert!(
            !daemon.contains("rerun with --fix to remove"),
            "the direct path's advice would be false here: {daemon}"
        );

        let direct = render_human(&report_with_orphans(IndexAccess::Direct, &["gone.md"]));
        assert!(
            direct.contains("rerun with --fix to remove: gone.md"),
            "the direct path keeps the advice that works there: {direct}"
        );
    }

    /// An index nobody could read counts once for the machine, so the exit
    /// code says something is wrong without inflating the count by one per
    /// domain.
    #[test]
    fn an_unreadable_index_counts_as_exactly_one_problem() {
        let mut report = DoctorReport {
            index: IndexAccess::Unavailable {
                reason: "the index at /kb/index.db could not be opened".to_string(),
            },
            domains: vec![
                DomainDoctor {
                    name: "eng".to_string(),
                    path_exists: true,
                    manifest_present: true,
                    ..Default::default()
                },
                DomainDoctor {
                    name: "docs".to_string(),
                    path_exists: true,
                    manifest_present: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(report.remaining_problems(), 1);

        report.index = IndexAccess::Daemon;
        assert_eq!(
            report.remaining_problems(),
            0,
            "a run served by the daemon read the index, so there is nothing to report"
        );
    }

    #[tokio::test]
    async fn a_declared_alias_suppresses_its_cluster() {
        let doctor = tags_doctor_over("\n## Tag Aliases\n\n- colours -> colour\n").await;
        assert!(
            !doctor
                .clusters
                .iter()
                .any(|c| c.tags.contains(&"colours".to_string())),
            "the alias folds colours onto colour, so the cluster is suppressed: {:?}",
            doctor.clusters
        );
    }

    // `relative_slash_path` - the E001-to-unindexed matching helper. These run
    // on every platform, including the Windows CI leg the regression showed up
    // on: a duplicate-key finding was silently falling back into `unindexed`
    // instead of `unsyncable` because a failed `strip_prefix` used to keep the
    // absolute path, which can never equal a relative entry.

    #[test]
    fn relative_slash_path_matches_a_nested_file_under_the_same_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let nested = root.join("a").join("b").join("c.md");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "x").unwrap();

        // The fast path: `nested` was built by literally joining `root`, the
        // shape every real caller (`markdown_rel_paths`'s own walk) produces,
        // so this must resolve without ever touching the canonicalize fallback.
        assert_eq!(relative_slash_path(root, &nested), "a/b/c.md");
    }

    #[test]
    fn relative_slash_path_falls_back_to_a_file_name_rather_than_an_absolute_path() {
        // A multi-component absolute path (forward slashes parse as
        // separators on every platform, Windows included) that shares no
        // component prefix with `root` and does not exist, so both the fast
        // path and the canonicalize fallback miss. This is the "verbatim
        // prefix disagrees with a plain root" failure's general shape - two
        // absolute paths that cannot be reconciled at all - proving the
        // degrade-safely half: a total non-match still returns a short,
        // non-empty, root-relative-looking value (just the file name) rather
        // than the full absolute string the old code kept on a failed strip,
        // which could never equal a relative `unindexed` entry and was the
        // bug. The Windows-specific `\\?\C:\...` prefix parsing itself is not
        // reproducible on a non-Windows path (backslashes are plain filename
        // characters there, not separators) - that trigger is only provable
        // by Windows CI; this test and the next one prove the fallback
        // mechanism handles a genuine mismatch correctly once one occurs.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let unrelated = Path::new("/definitely/not/under/root/a/b/bad.md");

        let result = relative_slash_path(root, unrelated);
        assert_eq!(
            result, "bad.md",
            "falls back to just the file name, never the full absolute path"
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_slash_path_matches_when_the_root_and_the_path_reach_the_same_file_through_different_forms()
     {
        // A symlink stands in for the Windows failure's actual shape: two
        // absolute paths, both real and both naming the same file, that do
        // not share a literal component prefix (the verbatim-prefixed root
        // config canonicalized against a plain re-walk, there; a symlinked
        // root against its real target, here). `strip_prefix` fails on both
        // for the same reason - the component sequences genuinely differ -
        // and `dunce::canonicalize` is what reconciles them in both cases, so
        // this proves the fallback mechanism the Windows fix relies on
        // actually works, even though it cannot reproduce the Windows-only
        // verbatim-prefix trigger itself (Windows CI is the proof for that).
        let dir = tempfile::tempdir().unwrap();
        let real_root = dir.path().join("real");
        std::fs::create_dir_all(real_root.join("a").join("b")).unwrap();
        std::fs::write(real_root.join("a").join("b").join("c.md"), "x").unwrap();

        let linked_root = dir.path().join("linked");
        std::os::unix::fs::symlink(&real_root, &linked_root).unwrap();

        // `root` is given through the symlink; `p` is the file's canonical,
        // non-symlinked path - the same mismatch shape a canonicalized config
        // path and a plain re-walked one would produce.
        let p = real_root.join("a").join("b").join("c.md");
        assert_eq!(relative_slash_path(&linked_root, &p), "a/b/c.md");
    }

    // --- rows whose domain nobody registers any more --------------------------

    /// A report carrying nothing but one orphaned-domain section, which is
    /// what the render and the problem count are read on below. The binary
    /// tests cover the never-stamped case a real 0.17.0 index produces; these
    /// cover the branches a fixture cannot age into.
    fn orphan_report(
        domains: Vec<OrphanedDomainDoctor>,
        skipped: Option<String>,
        fix: bool,
    ) -> DoctorReport {
        DoctorReport {
            orphaned_rows: Some(OrphanedRowsDoctor {
                domains,
                skipped,
                error: None,
            }),
            fix,
            ..DoctorReport::default()
        }
    }

    // ---- Claude Desktop record ----

    fn desktop_record(version: &str) -> crystalline_core::desktop_record::DesktopRecord {
        use crystalline_core::desktop_record::{DesktopRecord, ExtensionRecord};
        DesktopRecord {
            extension: Some(ExtensionRecord {
                version: version.to_string(),
                binary: "/opt/homebrew/bin/crystalline".to_string(),
                shim_sha256: crystalline_core::desktop_extension::shim_sha256(),
                file: "/state/claude-desktop/crystalline.mcpb".to_string(),
                built_at: "2026-11-04T10:00:00Z".to_string(),
                opened: true,
            }),
            offered: Some(env!("CARGO_PKG_VERSION").to_string()),
            ..DesktopRecord::default()
        }
    }

    #[test]
    fn a_launcher_below_the_minimum_is_outdated() {
        assert!(assess_desktop(&desktop_record("0.23.0"), |_| true).launcher_outdated);
        assert!(!assess_desktop(&desktop_record("0.24.0"), |_| true).launcher_outdated);
        assert!(!assess_desktop(&desktop_record("nonsense"), |_| true).launcher_outdated);
    }

    #[test]
    fn a_binary_that_does_not_run_is_missing() {
        assert!(assess_desktop(&desktop_record("0.30.0"), |_| false).binary_missing);
        assert!(!assess_desktop(&desktop_record("0.30.0"), |_| true).binary_missing);
    }

    #[test]
    fn a_binary_in_a_cellar_folder_is_flagged() {
        let mut record = desktop_record("0.30.0");
        record.extension.as_mut().unwrap().binary =
            "/opt/homebrew/Cellar/crystalline/0.30.0/bin/crystalline".to_string();
        assert!(assess_desktop(&record, |_| true).binary_in_cellar);
        assert!(!assess_desktop(&desktop_record("0.30.0"), |_| true).binary_in_cellar);
    }

    #[test]
    fn a_different_shim_hash_is_a_changed_launcher() {
        let mut record = desktop_record("0.30.0");
        assert!(!assess_desktop(&record, |_| true).launcher_changed);
        record.extension.as_mut().unwrap().shim_sha256 = "0".repeat(64);
        assert!(assess_desktop(&record, |_| true).launcher_changed);
    }

    #[test]
    fn an_older_extension_with_no_offer_is_pending() {
        let mut record = desktop_record("0.1.0");
        assert!(!assess_desktop(&record, |_| true).update_pending);
        record.offered = None;
        assert!(assess_desktop(&record, |_| true).update_pending);
        let own = env!("CARGO_PKG_VERSION");
        assert!(!assess_desktop(&desktop_record(own), |_| true).update_pending);
    }

    #[test]
    fn a_different_skill_hash_is_a_changed_skill() {
        use crystalline_core::desktop_record::SkillRecord;
        let asset = crystalline_core::skill("crystalline-intelligence").unwrap();
        let mut record = desktop_record("0.30.0");
        assert!(!assess_desktop(&record, |_| true).skill_changed);
        let mut skill = SkillRecord {
            name: asset.name.to_string(),
            sha256: crystalline_core::desktop_extension::sha256_hex(asset.content.as_bytes()),
            file: "/dl/crystalline-intelligence.zip".to_string(),
            saved_at: "2026-11-04T10:00:00Z".to_string(),
        };
        record.skill = Some(skill.clone());
        assert!(!assess_desktop(&record, |_| true).skill_changed);
        skill.sha256 = "0".repeat(64);
        record.skill = Some(skill);
        assert!(assess_desktop(&record, |_| true).skill_changed);
    }

    #[test]
    fn the_desktop_section_prints_each_warning_and_the_footer() {
        let mut d = assess_desktop(&desktop_record("0.23.0"), |_| false);
        d.record_path = "/state/claude-desktop.json".to_string();
        d.bundle = Some("missing".to_string());
        let out = render_human(&DoctorReport {
            claude_desktop: Some(d),
            ..DoctorReport::default()
        });
        assert!(out.contains("claude desktop (/state/claude-desktop.json):"));
        assert!(out.contains("  extension built 2026-11-04T10:00:00Z for Crystalline 0.23.0, runs /opt/homebrew/bin/crystalline"));
        assert!(out.contains("  [warning] the extension is older than this Crystalline supports. Run: crystalline install claude-desktop"));
        assert!(out.contains("  [warning] /opt/homebrew/bin/crystalline is gone, so the extension falls back to its own search. Run: crystalline install claude-desktop"));
        assert!(out.contains("is gone. Run: crystalline install claude-desktop"));
        assert!(out.contains("  Crystalline cannot see what Claude Desktop has installed. These lines show what Crystalline did last."));
    }

    #[test]
    fn no_desktop_record_prints_nothing_and_adds_no_json_key() {
        let report = DoctorReport::default();
        assert!(!render_human(&report).contains("claude desktop"));
        let json = serde_json::to_value(&report).unwrap();
        assert!(json.get("claude_desktop").is_none());
    }

    // ---- Claude Desktop checks against the disk (stub binaries) ----

    #[cfg(unix)]
    fn stub(dir: &Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("crystalline");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    /// A record file in `dir` pinning `binary` and a complete bundle.
    #[cfg(unix)]
    fn planted(dir: &Path, binary: &str, bundle: Option<&[u8]>) -> std::path::PathBuf {
        let mut record = desktop_record("0.30.0");
        let file = dir.join("crystalline.mcpb");
        {
            let ext = record.extension.as_mut().unwrap();
            ext.binary = binary.to_string();
            ext.file = file.display().to_string();
        }
        match bundle {
            Some(bytes) => std::fs::write(&file, bytes).unwrap(),
            None => {
                use crystalline_core::desktop_extension::{Bundle, files, pack};
                let whole = pack(&files(
                    Bundle::Hollow {
                        binary: Some(binary),
                    },
                    "0.30.0",
                ))
                .unwrap();
                std::fs::write(&file, whole).unwrap();
            }
        }
        let path = dir.join("claude-desktop.json");
        crystalline_core::desktop_record::save(&path, &record).unwrap();
        path
    }

    const LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

    #[cfg(unix)]
    #[test]
    fn a_binary_printing_an_older_version_gets_the_older_warning() {
        let dir = tempfile::tempdir().unwrap();
        let bin = stub(dir.path(), "echo 'crystalline 0.1.0'");
        let record = planted(dir.path(), &bin, None);
        let d = check_claude_desktop_at(&record, LIMIT).unwrap();
        assert_eq!(d.binary_version.as_deref(), Some("0.1.0"));
        assert!(d.binary_older);
        let mut out = String::new();
        render_claude_desktop(&mut out, &d);
        assert!(out.contains(&format!(
            "  [warning] {bin} runs Crystalline 0.1.0, which is older than this one. Run: crystalline install claude-desktop"
        )), "{out}");
    }

    #[cfg(unix)]
    #[test]
    fn a_binary_printing_this_or_a_newer_version_gets_no_older_warning() {
        for version in [env!("CARGO_PKG_VERSION"), "99.0.0"] {
            let dir = tempfile::tempdir().unwrap();
            let bin = stub(dir.path(), &format!("echo 'crystalline {version}'"));
            let record = planted(dir.path(), &bin, None);
            let d = check_claude_desktop_at(&record, LIMIT).unwrap();
            assert_eq!(d.binary_version.as_deref(), Some(version));
            assert!(!d.binary_older);
            assert_eq!(d.bundle, None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_binary_that_sleeps_past_the_limit_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let bin = stub(dir.path(), "sleep 30");
        let record = planted(dir.path(), &bin, None);
        let started = std::time::Instant::now();
        let d = check_claude_desktop_at(&record, std::time::Duration::from_millis(200)).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(d.binary_version, None);
        assert!(!d.binary_older);
    }

    #[cfg(unix)]
    #[test]
    fn a_binary_that_floods_its_output_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let bin = stub(
            dir.path(),
            "echo 'crystalline 0.1.0'; yes x | head -c 1000000",
        );
        let started = std::time::Instant::now();
        let version = binary_version(Path::new(&bin), std::time::Duration::from_secs(30));
        assert_eq!(version.as_deref(), Some("0.1.0"));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn the_bundle_is_checked_against_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let bin = stub(dir.path(), "echo 'crystalline 99.0.0'");
        // Missing: the planted file is removed again.
        let record = planted(dir.path(), &bin, None);
        std::fs::remove_file(dir.path().join("crystalline.mcpb")).unwrap();
        let d = check_claude_desktop_at(&record, LIMIT).unwrap();
        assert_eq!(d.bundle.as_deref(), Some("missing"));
        let file = dir.path().join("crystalline.mcpb").display().to_string();
        let mut out = String::new();
        render_claude_desktop(&mut out, &d);
        assert!(out.contains(&format!(
            "  [warning] the extension file {file} is gone. Run: crystalline install claude-desktop"
        )), "{out}");
        // Incomplete: a truncated zip.
        planted(dir.path(), &bin, None);
        let whole = std::fs::read(dir.path().join("crystalline.mcpb")).unwrap();
        let record = planted(dir.path(), &bin, Some(&whole[..whole.len() / 2]));
        let d = check_claude_desktop_at(&record, LIMIT).unwrap();
        assert_eq!(d.bundle.as_deref(), Some("incomplete"));
        let mut out = String::new();
        render_claude_desktop(&mut out, &d);
        assert!(out.contains(&format!(
            "  [warning] the extension file {file} is not a complete extension. Run: crystalline install claude-desktop"
        )), "{out}");
    }

    #[test]
    fn an_unreadable_record_is_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude-desktop.json");
        std::fs::write(&path, "{ not json").unwrap();
        let d = check_claude_desktop_at(&path, LIMIT).unwrap();
        let reason = d.record_error.clone().unwrap();
        assert!(reason.contains("it is not valid JSON"), "{reason}");
        let mut out = String::new();
        render_claude_desktop(&mut out, &d);
        assert!(out.contains(&format!(
            "  [warning] the record could not be read: {reason}. Run: crystalline install claude-desktop"
        )), "{out}");
    }

    #[test]
    fn the_cellar_and_pending_warnings_have_their_exact_text() {
        let mut record = desktop_record("0.1.0");
        record.offered = None;
        record.extension.as_mut().unwrap().binary =
            "/opt/homebrew/Cellar/crystalline/0.1.0/bin/crystalline".to_string();
        let d = assess_desktop(&record, |_| true);
        let mut out = String::new();
        render_claude_desktop(&mut out, &d);
        assert!(out.contains("  [warning] /opt/homebrew/Cellar/crystalline/0.1.0/bin/crystalline sits in a versioned Homebrew folder that an upgrade removes. Put a stable crystalline first on PATH, for example /opt/homebrew/bin. Then run: crystalline install claude-desktop"), "{out}");
        assert!(out.contains("  [warning] the extension is for Crystalline 0.1.0, and no update was offered to Claude Desktop yet. It is offered when Claude Desktop next starts the extension. Or run: crystalline install claude-desktop"), "{out}");
    }

    fn orphan(name: &str, engrams: i64, age_days: Option<i64>) -> OrphanedDomainDoctor {
        OrphanedDomainDoctor {
            name: name.to_string(),
            kind: "file".to_string(),
            engrams,
            age_days,
            collectable: true,
            collected: false,
            kept: None,
            row_dropped: false,
            row_droppable: false,
        }
    }

    /// The message 0.17.0 got wrong: it told the truth about the rows and then
    /// named the heaviest command in the tool as the only way out. The honest
    /// text says the rows answer nothing any more and names the one command
    /// that ends them now.
    #[test]
    fn an_aged_orphan_is_named_with_its_age_and_a_proportionate_remedy() {
        let report = orphan_report(vec![orphan("gone", 30, Some(13))], None, false);
        let out = render_human(&report);
        assert!(out.contains("gone: 30 engram rows"), "{out}");
        assert!(out.contains("last seen registered 13 days ago"), "{out}");
        assert!(out.contains("not served any more"), "{out}");
        assert!(out.contains("crystalline doctor --fix"), "{out}");
        assert!(
            !out.to_lowercase().contains("reindex"),
            "a full reindex is never the advice: {out}"
        );
        assert_eq!(
            report.remaining_problems(),
            1,
            "rows nobody has collected yet are one problem apiece"
        );
    }

    /// Collected is not a problem: the run that was asked did the work, and it
    /// says what it did without claiming anything about the files on disk,
    /// which it never touched.
    #[test]
    fn a_collected_orphan_is_reported_and_not_counted() {
        let mut row = orphan("gone", 30, Some(13));
        row.collected = true;
        let report = orphan_report(vec![row], None, true);
        let out = render_human(&report);
        assert!(out.contains("collected 30 engram rows of 'gone'"), "{out}");
        assert!(out.contains("files on disk are untouched"), "{out}");
        assert_eq!(report.remaining_problems(), 0);
    }

    /// A virtual domain's rows are the knowledge itself rather than a copy of
    /// it, so no sweep and no `--fix` ends them: the line names the command
    /// that asks first, and counting it a problem would fail doctor forever
    /// over a state with no remedy here.
    #[test]
    fn a_virtual_orphan_is_reported_and_never_counted() {
        let row = OrphanedDomainDoctor {
            name: "vault".to_string(),
            kind: "virtual".to_string(),
            engrams: 12,
            age_days: Some(409),
            collectable: false,
            collected: false,
            kept: Some("virtual".to_string()),
            row_dropped: false,
            row_droppable: false,
        };
        let report = orphan_report(vec![row], None, false);
        let out = render_human(&report);
        assert!(
            out.contains("vault: 12 engram rows in a virtual domain"),
            "{out}"
        );
        assert!(
            out.contains("crystalline domain remove vault --purge"),
            "{out}"
        );
        assert!(
            !out.contains("crystalline doctor --fix"),
            "a --fix that would do nothing is not offered: {out}"
        );
        assert_eq!(report.remaining_problems(), 0);
    }

    /// A read-only instance collects nothing and says so, with the rows it
    /// would have collected still named: that operator is exactly the one who
    /// wants to know what is sitting there.
    #[test]
    fn a_read_only_instance_lists_the_rows_and_says_nothing_was_collected() {
        let row = OrphanedDomainDoctor {
            collectable: false,
            kept: Some("read_only".to_string()),
            ..orphan("gone", 30, Some(13))
        };
        let report = orphan_report(
            vec![row],
            Some(
                "this instance is read-only; the registered domains were stamped and nothing was \
                 removed"
                    .to_string(),
            ),
            false,
        );
        let out = render_human(&report);
        assert!(out.contains("gone: 30 engram rows"), "{out}");
        assert!(
            out.contains("This instance is read-only and collects nothing"),
            "the row says what will happen to it: {out}"
        );
        assert!(
            out.contains("until a writable instance sweeps them")
                && out.contains("`crystalline doctor --fix` is run against one"),
            "and where a collection can be had: {out}"
        );
        assert!(
            !out.contains("will be collected;"),
            "never a collection this instance will not make: {out}"
        );
        assert!(
            out.contains("nothing was collected: this instance is read-only"),
            "and the run's own line agrees with the row's: {out}"
        );
        assert_eq!(report.remaining_problems(), 0);
    }

    /// A domain another instance hosts over a shared database is being served
    /// by that instance right now, and the engine guards its rows on both
    /// paths, so the two things the old fallthrough said about it - not served,
    /// and due for collection - were both false.
    #[test]
    fn a_domain_hosted_by_another_instance_is_its_peers_to_serve() {
        let row = OrphanedDomainDoctor {
            collectable: false,
            kept: Some("hosted_elsewhere".to_string()),
            ..orphan("shared", 30, Some(13))
        };
        let report = orphan_report(vec![row], None, false);
        let out = render_human(&report);
        assert!(
            out.contains("Another instance hosts this domain over the shared database"),
            "the reason is named: {out}"
        );
        assert!(
            out.contains("not this instance's to collect"),
            "and the consequence: {out}"
        );
        assert!(
            !out.contains("will be collected"),
            "nothing promises a collection that will never happen: {out}"
        );
        assert!(
            !out.contains("not served any more"),
            "and nothing claims the peer stopped serving them: {out}"
        );
        assert_eq!(report.remaining_problems(), 0);
    }

    /// A reason this build does not know must not borrow the sentence of one
    /// it does. The line says only what is true of every kept row and names
    /// the word.
    #[test]
    fn a_kept_reason_this_build_does_not_know_claims_nothing() {
        let row = OrphanedDomainDoctor {
            collectable: false,
            kept: Some("some_future_reason".to_string()),
            ..orphan("gone", 30, Some(13))
        };
        let out = render_human(&orphan_report(vec![row], None, false));
        assert!(
            out.contains("this instance is not collecting them (some_future_reason)"),
            "{out}"
        );
        assert!(!out.contains("will be collected"), "{out}");
    }

    /// The state Task 3 left for a container configured entirely by
    /// environment variables: nothing could be considered, so nothing may be
    /// called deregistered.
    #[test]
    fn an_unreadable_configuration_is_not_reported_as_a_deregistration() {
        let report = orphan_report(
            Vec::new(),
            Some(
                "the configuration could not be read, and a domain cannot be shown absent from a \
                 file nobody can read; nothing was stamped and nothing collected"
                    .to_string(),
            ),
            false,
        );
        let out = render_human(&report);
        assert!(
            !out.contains("domains no longer registered"),
            "a header that asserts a deregistration nobody established: {out}"
        );
        assert!(
            out.contains("not checked: the configuration could not be read"),
            "the reader is told why instead: {out}"
        );
        assert_eq!(report.remaining_problems(), 0);
    }

    /// A daemon that refused the request, or an index that failed under it,
    /// reads as a check that did not happen rather than as a clean bill.
    #[test]
    fn an_engine_failure_is_said_out_loud_rather_than_left_blank() {
        let report = DoctorReport {
            orphaned_rows: Some(OrphanedRowsDoctor {
                error: Some("unknown ctl command 'collect_orphaned_domains'".to_string()),
                ..OrphanedRowsDoctor::default()
            }),
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains("not checked: unknown ctl command"),
            "the failure is in the report: {out}"
        );
        assert!(
            !out.contains("domains no longer registered"),
            "and it claims nothing about what is there: {out}"
        );
    }

    /// The route gate is a question about a Turso file, and only a Turso file.
    /// A Postgres install keeps its index in a server and a daemon answers
    /// over a socket, so gating either on that file suppressed the section on
    /// an install with plenty to report.
    #[test]
    fn the_route_gate_only_asks_about_a_turso_file() {
        // Turso, no daemon: the file is the whole question.
        assert!(orphan_check_has_a_route(false, true, true));
        assert!(
            !orphan_check_has_a_route(false, true, false),
            "a machine that never synced is not given an index to prove it has no orphans"
        );
        // Postgres, no daemon: there is no file to ask about.
        assert!(
            orphan_check_has_a_route(false, false, false),
            "a Postgres install is checked over its own backend"
        );
        // A daemon answers whatever it serves.
        assert!(
            orphan_check_has_a_route(true, true, false),
            "a daemon answers over its socket, file or no file"
        );
    }

    /// An empty row a removed domain left behind is a warning that says what
    /// it blocks and that `--fix` drops it; it never counts toward the exit
    /// code, before or after the drop.
    #[test]
    fn an_empty_leftover_row_is_a_warning_until_dropped() {
        let mut row = orphan("platform", 0, None);
        row.collectable = false;
        row.kept = Some("no_rows".to_string());
        row.row_droppable = true;
        let report = orphan_report(vec![row.clone()], None, false);
        let out = render_human(&report);
        assert!(
            out.contains("platform: an empty row left behind by a removed domain")
                && out.contains("`crystalline doctor --fix` drops it")
                && !out.contains("[problem] platform"),
            "{out}"
        );
        assert_eq!(report.remaining_problems(), 0);

        row.row_droppable = false;
        row.row_dropped = true;
        let report = orphan_report(vec![row], None, true);
        let out = render_human(&report);
        assert!(
            out.contains("dropped the empty row of removed domain 'platform'"),
            "{out}"
        );
        assert_eq!(report.remaining_problems(), 0);
    }

    /// A waiting adoption is a warning that says why when that is known and
    /// names the manual rename when it is not; neither is counted.
    #[test]
    fn a_waiting_adoption_is_explained_and_not_counted() {
        let report = DoctorReport {
            names: Some(NamesDoctor {
                adoption_pending: vec![
                    AdoptionPendingDoctor {
                        domain: "eng".to_string(),
                        canonical: "platform".to_string(),
                        canonical_seen: None,
                        reason: Some("run `crystalline doctor --fix` to drop it".to_string()),
                    },
                    AdoptionPendingDoctor {
                        domain: "ops".to_string(),
                        canonical: "operations".to_string(),
                        canonical_seen: None,
                        reason: None,
                    },
                ],
                ..NamesDoctor::default()
            }),
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains(
                "domain 'eng' says its name is 'platform' but is still called 'eng' here: run `crystalline doctor --fix` to drop it"
            ),
            "{out}"
        );
        assert!(
            out.contains("crystalline domain rename ops operations --local"),
            "{out}"
        );
        assert_eq!(report.remaining_problems(), 0);
    }

    /// A MANIFEST rename nobody finished or kept is a problem that names
    /// both names and `--fix`; once `--fix` finished it, the run says so and
    /// counts nothing. A finish that failed is named with its reason.
    #[test]
    fn doctor_lists_a_pending_rename_and_fix_finishes_it() {
        let pending = RenamePendingDoctor {
            domain: "eng".to_string(),
            from: "eng".to_string(),
            to: "platform".to_string(),
            seen_at: "2026-10-21T08:00:00Z".to_string(),
        };
        let report = DoctorReport {
            names: Some(NamesDoctor {
                rename_pending: vec![pending.clone()],
                ..NamesDoctor::default()
            }),
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 1);
        let out = render_human(&report);
        assert!(
            out.contains(
                "[problem] domain 'eng' was renamed from 'eng' to 'platform' in its MANIFEST, and its links still use the old name. Rerun with --fix to finish the rename, or keep the links as they are from the banner in Fluid"
            ),
            "{out}"
        );

        let fixed = DoctorReport {
            names: Some(NamesDoctor {
                renames_finished: vec!["eng".to_string()],
                ..NamesDoctor::default()
            }),
            fix: true,
            ..DoctorReport::default()
        };
        assert_eq!(fixed.remaining_problems(), 0);
        let out = render_human(&fixed);
        assert!(
            out.contains("finished the rename of domain 'eng' from its MANIFEST"),
            "{out}"
        );

        let failed = DoctorReport {
            names: Some(NamesDoctor {
                rename_pending: vec![pending],
                rename_fix_errors: vec!["eng: the index is busy".to_string()],
                ..NamesDoctor::default()
            }),
            fix: true,
            ..DoctorReport::default()
        };
        assert_eq!(failed.remaining_problems(), 1);
        let out = render_human(&failed);
        assert!(
            out.contains("--fix could not finish a MANIFEST rename: eng: the index is busy"),
            "{out}"
        );
    }

    /// Local-only spellings count once per file, and a file whose fix waits
    /// in a review draft is shown as such and not counted, with no line
    /// claiming the file could not be written.
    #[test]
    fn local_spellings_count_per_file_and_a_drafted_fix_is_not_counted() {
        let entry = |path: &str, spelling: &str, in_draft: bool| LocalSpellingDoctor {
            domain: "ops".to_string(),
            path: path.to_string(),
            spelling: spelling.to_string(),
            canonical: format!("{spelling}-team"),
            count: 1,
            in_draft,
        };
        let report = DoctorReport {
            names: Some(NamesDoctor {
                local_spellings: vec![
                    entry("a.md", "eng", false),
                    entry("a.md", "ops", false),
                    entry("b.md", "eng", true),
                ],
                fixed: Some(0),
                ..NamesDoctor::default()
            }),
            fix: true,
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 1, "one open file");
        let out = render_human(&report);
        assert!(
            out.contains("1 link that names a domain by a name only this machine uses is fixed in a draft that waits for review"),
            "{out}"
        );

        let drafted_only = DoctorReport {
            names: Some(NamesDoctor {
                local_spellings: vec![entry("b.md", "eng", true)],
                fixed: Some(0),
                ..NamesDoctor::default()
            }),
            fix: true,
            ..DoctorReport::default()
        };
        assert_eq!(drafted_only.remaining_problems(), 0);
        let out = render_human(&drafted_only);
        assert!(!out.contains("could not be written"), "{out}");
        assert!(!out.contains("[problem]"), "{out}");
    }

    /// Task 7: the contradictions row - off, or the model with its download
    /// state and pending count - never counts toward the exit code, and its
    /// stale-checkpoint line is separate from the embedding row's.
    #[test]
    fn the_contradictions_row_says_off_or_names_the_model_and_never_counts_as_a_problem() {
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.contradictions = Some(serde_json::json!({
            "profile": "off", "model": null, "repo": null, "downloaded": null,
            "reason": null, "pending_pairs": null, "failing_pairs": null,
            "last_error": null, "load_failed": false, "embedding_pending": false,
            "stale_checkpoints": [],
        }));
        assert!(render_human(&report).contains("contradictions: off"));

        report.contradictions = Some(serde_json::json!({
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "repo": "MoritzLaurer/mDeBERTa-v3-base-xnli-multilingual-nli-2mil7",
            "downloaded": false, "reason": "the daemon downloads it on its first pass",
            "pending_pairs": 3, "failing_pairs": 0, "last_error": null,
            "load_failed": false, "embedding_pending": false,
            "stale_checkpoints": ["MoritzLaurer/multilingual-MiniLMv2-L12-mnli-xnli"],
        }));
        let out = render_human(&report);
        assert!(
            out.contains("contradictions: full, mdeberta-v3-base-xnli-2mil7 (not downloaded: the daemon downloads it on its first pass), 3 pairs pending"),
            "{out}"
        );
        assert!(
            out.contains("  1 stale NLI checkpoint no profile uses now, still on disk: MoritzLaurer/multilingual-MiniLMv2-L12-mnli-xnli"),
            "{out}"
        );
        assert_eq!(
            report.remaining_problems(),
            0,
            "the row never changes the exit code"
        );
    }

    /// L1, shared with `crystalline status` through `contradiction_wait_reason`
    /// (lesson 36: doctor never recomputes its own diagnosis): a load failure
    /// and a parked batch failure render differently even though both carry
    /// `last_error`, and a pending count of zero says so when coverage is
    /// still incomplete.
    #[test]
    fn the_contradictions_row_names_the_daemons_wait_reason_like_status_does() {
        let mut report = report_with_orphans(IndexAccess::Daemon, &[]);
        report.contradictions = Some(serde_json::json!({
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "repo": "MoritzLaurer/mDeBERTa-v3-base-xnli-multilingual-nli-2mil7",
            "downloaded": true, "reason": null, "pending_pairs": 1,
            "failing_pairs": 0, "last_error": "contradiction model error: offline",
            "load_failed": true, "embedding_pending": false,
            "stale_checkpoints": [],
        }));
        let out = render_human(&report);
        assert!(
            out.contains(
                "1 pair pending, the model could not be loaded: contradiction model error: offline"
            ),
            "{out}"
        );
        assert!(
            out.contains(
                "not retried until evolve.contradictions is set again or the daemon restarts"
            ),
            "the remedy is on its own line: {out}"
        );
        assert!(
            out.contains("crystalline config set evolve.contradictions full"),
            "{out}"
        );

        report.contradictions = Some(serde_json::json!({
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "repo": "MoritzLaurer/mDeBERTa-v3-base-xnli-multilingual-nli-2mil7",
            "downloaded": true, "reason": null, "pending_pairs": 0,
            "failing_pairs": 0, "last_error": null, "load_failed": false,
            "embedding_pending": true, "stale_checkpoints": [],
        }));
        let out = render_human(&report);
        assert!(
            out.contains("0 pairs pending, embedding not finished for some candidates"),
            "{out}"
        );
    }

    /// The common offline-first-use shape: the model is not downloaded AND
    /// the load failed, so `contradiction_summary` must not also parrot
    /// `last_error` into the "not downloaded" parenthetical - the wait
    /// reason already carries it once.
    #[test]
    fn a_failed_load_that_never_downloaded_names_the_error_exactly_once() {
        let mut report = report_with_orphans(IndexAccess::Daemon, &[]);
        report.contradictions = Some(serde_json::json!({
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "repo": "MoritzLaurer/mDeBERTa-v3-base-xnli-multilingual-nli-2mil7",
            "downloaded": false, "reason": null, "pending_pairs": 1,
            "failing_pairs": 0, "last_error": "contradiction model error: offline",
            "load_failed": true, "embedding_pending": false,
            "stale_checkpoints": [],
        }));
        let out = render_human(&report);
        assert_eq!(
            out.matches("contradiction model error: offline").count(),
            1,
            "{out}"
        );
        assert!(
            out.contains("(not downloaded), 1 pair pending, the model could not be loaded: contradiction model error: offline"),
            "{out}"
        );
    }

    /// A direct read (no daemon answered) never claims to know the pending
    /// count.
    #[test]
    fn the_contradictions_row_says_pending_is_not_counted_without_a_daemon() {
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.contradictions = Some(serde_json::json!({
            "profile": "full", "model": "mdeberta-v3-base-xnli-2mil7",
            "repo": "MoritzLaurer/mDeBERTa-v3-base-xnli-multilingual-nli-2mil7",
            "downloaded": true, "reason": null, "pending_pairs": null,
            "failing_pairs": null, "last_error": null, "load_failed": false,
            "embedding_pending": false, "stale_checkpoints": [],
        }));
        let out = render_human(&report);
        assert!(out.contains("not counted yet"), "{out}");
    }

    /// Plan correction 14: the embedding row's cached-model listing must not
    /// mark an NLI checkpoint stale - the contradictions row lists those.
    #[test]
    fn nli_checkpoints_are_not_listed_as_stale_embedding_models() {
        assert!(!is_embedding_listing(
            crystalline_index::nli::NLI_MODELS[0].repo
        ));
        for retired in crystalline_index::nli::RETIRED_NLI_REPOS {
            assert!(
                !is_embedding_listing(retired),
                "a retired NLI checkpoint is not an embedding model either: {retired}"
            );
        }
        assert!(is_embedding_listing("BAAI/bge-small-en-v1.5"));
    }

    /// A config file that still says `light` or `english-only` (a development
    /// build's) reads as off, and doctor says the value is not known and what
    /// is accepted. The summary is built by the real `contradiction_summary`,
    /// so this is the path a stale file takes.
    #[test]
    fn doctor_names_a_removed_profile_as_not_known_and_lists_the_accepted_values() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        for removed in ["light", "english-only"] {
            let summary = contradiction_summary(&cfg_with_profile(removed), None, None);
            assert_eq!(summary["model"], serde_json::Value::Null, "{summary}");
            assert_eq!(summary["profile"], removed);
            let mut report = report_with_orphans(IndexAccess::Direct, &[]);
            report.contradictions = Some(summary);
            let out = render_human(&report);
            assert!(out.contains("contradictions: off ("), "{out}");
            assert!(out.contains(&format!("'{removed}'")), "{out}");
            assert!(out.contains("not a known value"), "{out}");
            assert!(out.contains("off or full"), "{out}");
        }
    }

    // --- contradiction_summary, driven directly ------------------------
    //
    // Every test above builds the JSON `report.contradictions` by hand and
    // only exercises `render_human`; that let two of the bugs the review
    // round caught (the doubled load-failure error, and a reason string
    // that should have been suppressed) through with every other test
    // green. These drive `contradiction_summary` itself, the function that
    // actually assembles the row.

    /// Guards every test below: `contradiction_summary` reads
    /// `CRYSTALLINE_MODELS_DIR` through `config::models_dir()`, env vars are
    /// process-global, and `cargo test --workspace` runs this file's tests
    /// on multiple threads (nextest gives each test its own process, but the
    /// canonical fallback does not) - the same convention as
    /// `crystalline-core`'s `MODELS_DIR_ENV_LOCK`.
    static MODELS_DIR_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Points `CRYSTALLINE_MODELS_DIR` at a directory for its lifetime and
    /// restores whatever the environment had on drop, even on panic.
    struct ModelsDirOverride {
        previous: Option<String>,
    }

    impl ModelsDirOverride {
        fn set(dir: &Path) -> ModelsDirOverride {
            let previous = std::env::var("CRYSTALLINE_MODELS_DIR").ok();
            unsafe {
                std::env::set_var("CRYSTALLINE_MODELS_DIR", dir);
            }
            ModelsDirOverride { previous }
        }
    }

    impl Drop for ModelsDirOverride {
        fn drop(&mut self) {
            match &self.previous {
                Some(v) => unsafe { std::env::set_var("CRYSTALLINE_MODELS_DIR", v) },
                None => unsafe { std::env::remove_var("CRYSTALLINE_MODELS_DIR") },
            }
        }
    }

    /// Doctor probes what a daemon on this configuration would use.
    #[test]
    fn the_device_probe_follows_the_acceleration_setting() {
        if std::env::var_os(crystalline_index::device::ACCELERATION_ENV).is_some() {
            return;
        }
        struct PutBack(bool);
        impl Drop for PutBack {
            fn drop(&mut self) {
                crystalline_index::device::set_acceleration_setting(self.0);
            }
        }
        let _put_back = PutBack(
            crystalline_index::device::acceleration_off()
                == Some(crystalline_index::device::OffBy::Setting),
        );
        let cfg: GlobalConfig =
            serde_yaml_ng::from_str("embeddings:\n  acceleration: off\n").unwrap();
        let probed = probe_device(&cfg).map(|d| d.to_string());
        assert_eq!(
            crystalline_index::device::acceleration_off(),
            Some(crystalline_index::device::OffBy::Setting)
        );
        if crystalline_index::device::ACCELERATION_BUILT_IN {
            assert_eq!(
                probed.as_deref(),
                Some("cpu (off by embeddings.acceleration)")
            );
        }
    }

    /// A `GlobalConfig` with `evolve.contradictions` set to `profile`.
    fn cfg_with_profile(profile: &str) -> GlobalConfig {
        GlobalConfig {
            evolve: Some(EvolveConfig {
                contradictions: Some(profile.to_string()),
            }),
            ..GlobalConfig::default()
        }
    }

    /// Fabricates a cached NLI checkpoint at
    /// `<dir>/<hub name>/snapshots/<commit>/model.safetensors`, the shape
    /// `weights_cached` reads (a config alone is not a download): the pinned
    /// commit for a checkpoint this build runs, any commit for a retired one.
    fn seed_nli_checkpoint(dir: &Path, repo: &str) {
        let commit = crystalline_index::nli::nli_model_by_repo(repo).map_or("abc", |m| m.revision);
        seed_nli_snapshot(dir, repo, commit);
    }

    fn seed_nli_snapshot(dir: &Path, repo: &str, commit: &str) {
        let snap = dir
            .join(crystalline_index::hub_dir_name(repo))
            .join("snapshots")
            .join(commit);
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::write(snap.join("model.safetensors"), b"w").unwrap();
    }

    #[test]
    fn contradiction_summary_off_names_no_model_and_no_pending() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let summary = contradiction_summary(&GlobalConfig::default(), None, None);
        assert_eq!(summary["profile"], "off");
        assert_eq!(summary["model"], serde_json::Value::Null);
        assert_eq!(summary["repo"], serde_json::Value::Null);
        assert_eq!(summary["downloaded"], serde_json::Value::Null);
        assert_eq!(summary["reason"], serde_json::Value::Null);
        assert_eq!(summary["pending_pairs"], serde_json::Value::Null);
        assert_eq!(summary["failing_pairs"], serde_json::Value::Null);
        assert_eq!(summary["load_failed"], false);
        assert_eq!(summary["embedding_pending"], false);
        assert_eq!(summary["stale_checkpoints"], serde_json::json!([]));
    }

    #[test]
    fn contradiction_summary_full_with_pending_from_a_running_daemon() {
        use crystalline_index::nli::{NliProfile, nli_model};
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        seed_nli_checkpoint(tmp.path(), nli_model(NliProfile::Full).repo);
        let _env = ModelsDirOverride::set(tmp.path());
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 12, "failing_pairs": 0, "last_error": null,
            "load_failed": false, "embedding_pending": false,
        }});
        let summary = contradiction_summary(&cfg_with_profile("full"), Some(&daemon), None);
        assert_eq!(summary["profile"], "full");
        assert_eq!(summary["model"], nli_model(NliProfile::Full).id);
        assert_eq!(summary["repo"], nli_model(NliProfile::Full).repo);
        assert_eq!(summary["downloaded"], true);
        assert_eq!(summary["reason"], serde_json::Value::Null);
        assert_eq!(summary["pending_pairs"], 12);
        assert_eq!(summary["stale_checkpoints"], serde_json::json!([]));
    }

    /// The contradiction model is fetched at a pinned commit, so another
    /// commit of the same repository on disk is not the download the daemon
    /// uses: the row says not downloaded, and never lists the live model's
    /// repository as a stale checkpoint.
    #[test]
    fn another_commit_of_the_live_nli_model_is_not_a_download() {
        use crystalline_index::nli::{NliProfile, nli_model};
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let full = nli_model(NliProfile::Full);
        seed_nli_snapshot(
            tmp.path(),
            full.repo,
            "0123456789abcdef0123456789abcdef01234567",
        );
        let _env = ModelsDirOverride::set(tmp.path());
        let summary = contradiction_summary(&cfg_with_profile("full"), None, None);
        assert_eq!(summary["downloaded"], false);
        assert!(summary["reason"].is_string(), "{summary}");
        assert_eq!(summary["stale_checkpoints"], serde_json::json!([]));
        seed_nli_snapshot(tmp.path(), full.repo, full.revision);
        let summary = contradiction_summary(&cfg_with_profile("full"), None, None);
        assert_eq!(summary["downloaded"], true);
    }

    /// The contradiction model runs on the embedding model's device pick, so
    /// doctor prints the probed device under its row the way it does under
    /// the embeddings block; off prints none.
    #[test]
    fn the_contradictions_row_names_the_probed_device() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let summary =
            contradiction_summary(&cfg_with_profile("full"), None, Some("metal".to_string()));
        assert_eq!(summary["device"], "metal");
        let mut report = report_with_orphans(IndexAccess::Direct, &[]);
        report.contradictions = Some(summary);
        let out = render_human(&report);
        let row = out
            .lines()
            .position(|l| l.starts_with("contradictions: full"))
            .unwrap_or_else(|| panic!("{out}"));
        assert_eq!(out.lines().nth(row + 1), Some("  device: metal"), "{out}");

        let off = contradiction_summary(&GlobalConfig::default(), None, None);
        assert!(off.get("device").is_none(), "{off}");
        report.contradictions = Some(off);
        let out = render_human(&report);
        assert!(
            !out.lines()
                .skip_while(|l| !l.starts_with("contradictions:"))
                .any(|l| l == "  device: metal"),
            "{out}"
        );
    }

    /// A running daemon's loaded model knows what the probe cannot: a GPU
    /// that failed after the load. Its device wins over the probe on both
    /// rows; with no model loaded the probe stands.
    #[test]
    fn the_daemons_loaded_device_wins_over_the_probe() {
        let runtime = "cpu (metal failed at runtime: inference: lost)";
        let daemon = serde_json::json!({
            "embeddings": { "device": runtime },
            "contradictions": { "device": runtime },
        });
        assert_eq!(
            live_device(Some(&daemon["embeddings"]), Some("metal".to_string())).as_deref(),
            Some(runtime)
        );
        let idle = serde_json::json!({ "device": null });
        assert_eq!(
            live_device(Some(&idle), Some("metal".to_string())).as_deref(),
            Some("metal"),
            "no model loaded: the probe"
        );
        assert_eq!(live_device(None, None), None);

        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let summary = contradiction_summary(
            &cfg_with_profile("full"),
            Some(&daemon),
            Some("metal".to_string()),
        );
        assert_eq!(summary["device"], runtime, "{summary}");
    }

    /// Final review M1: the row takes `read_only` and `load_retry` from the
    /// daemon, so its remedy on a read-only daemon is a restart, never the
    /// `config set` that daemon would refuse.
    #[test]
    fn a_read_only_daemons_load_failure_names_a_restart() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 1, "failing_pairs": 0,
            "last_error": "contradiction model error: bad weights",
            "load_failed": true, "load_retry": false, "read_only": true,
            "embedding_pending": false,
        }});
        let summary = contradiction_summary(&cfg_with_profile("full"), Some(&daemon), None);
        assert_eq!(summary["read_only"], true);
        assert_eq!(summary["load_retry"], false);
        let mut report = report_with_orphans(IndexAccess::Daemon, &[]);
        report.contradictions = Some(summary);
        let out = render_human(&report);
        assert!(
            out.contains("not retried until the daemon restarts (it serves read-only and refuses the setting); restart the daemon"),
            "{out}"
        );
        assert!(!out.contains("crystalline config set"), "{out}");
    }

    #[test]
    fn a_lock_folder_left_by_a_removed_model_is_listed_and_fix_removes_it() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let locks = tmp
            .path()
            .join(".locks")
            .join(crystalline_index::hub_dir_name("BAAI/bge-small-en-v1.5"));
        std::fs::create_dir_all(&locks).unwrap();
        std::fs::write(locks.join("abc.lock"), b"").unwrap();

        let found = check_model_locks(false, false).expect("the folder is reported");
        assert_eq!(found.stale, ["BAAI/bge-small-en-v1.5"]);
        assert!(found.removed.is_empty());
        assert!(locks.is_dir(), "without --fix nothing is removed");

        let read_only = check_model_locks(true, true).unwrap();
        assert!(
            read_only.removed.is_empty(),
            "a read-only instance removes nothing"
        );
        assert!(locks.is_dir());

        let fixed = check_model_locks(true, false).unwrap();
        assert_eq!(fixed.removed, ["BAAI/bge-small-en-v1.5"]);
        assert!(!locks.exists());
        assert!(
            check_model_locks(false, false).is_none(),
            "nothing is left to report"
        );
    }

    /// A lock folder whose model is gone but whose lock file somebody holds
    /// is a download in flight: doctor lists nothing and `--fix` keeps it,
    /// until the lock is let go.
    #[test]
    fn a_held_model_lock_is_never_listed_or_removed_by_doctor() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let locks = tmp
            .path()
            .join(".locks")
            .join(crystalline_index::hub_dir_name("BAAI/bge-small-en-v1.5"));
        std::fs::create_dir_all(&locks).unwrap();
        let held = std::fs::File::create(locks.join("abc.lock")).unwrap();
        held.lock().unwrap();
        assert!(
            check_model_locks(true, false).is_none(),
            "a held lock is a download in flight"
        );
        assert!(locks.join("abc.lock").is_file());
        drop(held);
        assert_eq!(
            check_model_locks(true, false).unwrap().removed,
            ["BAAI/bge-small-en-v1.5"],
            "let go, it is a leftover"
        );
    }

    /// A lock folder that is a symlink loses the link and never what it
    /// points at: the removal does not follow links.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_model_lock_folder_loses_the_link_and_never_its_target() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir_all(cache.join(".locks")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("keep.lock"), b"").unwrap();
        let _env = ModelsDirOverride::set(&cache);
        let link = cache
            .join(".locks")
            .join(crystalline_index::hub_dir_name("BAAI/bge-small-en-v1.5"));
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();

        let fixed = check_model_locks(true, false).expect("the linked folder is listed");
        assert_eq!(fixed.removed, ["BAAI/bge-small-en-v1.5"]);
        assert!(
            std::fs::symlink_metadata(&link).is_err(),
            "the link is gone"
        );
        assert!(
            elsewhere.join("keep.lock").is_file(),
            "what it pointed at is untouched"
        );
    }

    #[test]
    fn the_model_lock_line_names_the_folders_and_is_never_a_problem() {
        let mut report = DoctorReport {
            model_locks: Some(ModelLocksDoctor {
                stale: vec!["BAAI/bge-small-en-v1.5".to_string()],
                removed: Vec::new(),
            }),
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains("model cache: lock folders of models that are not cached any more: BAAI/bge-small-en-v1.5 (crystalline doctor --fix removes them)"),
            "{out}"
        );
        assert_eq!(report.remaining_problems(), 0);

        report.model_locks = Some(ModelLocksDoctor {
            stale: vec!["BAAI/bge-small-en-v1.5".to_string()],
            removed: vec!["BAAI/bge-small-en-v1.5".to_string()],
        });
        let out = render_human(&report);
        assert!(
            out.contains("model cache: removed the lock folders of models that are not cached any more: BAAI/bge-small-en-v1.5"),
            "{out}"
        );
    }

    /// V302: a remote embedding model has no measured line floor, so doctor
    /// names the reason from the config (a daemon's answer is not needed) and
    /// the row says the check does not run.
    #[test]
    fn contradiction_summary_names_a_missing_line_floor_from_the_config() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let mut cfg = cfg_with_profile("full");
        cfg.embeddings = Some(crate::config::EmbeddingsConfig {
            provider: "openai-compatible".to_string(),
            model: "text-embedding-3-small".to_string(),
            endpoint: None,
            api_key_env: None,
            region: None,
            dimensions: None,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        });
        let summary = contradiction_summary(&cfg, None, None);
        assert_eq!(summary["line_floor_missing"], true, "{summary}");
        assert_eq!(summary["line_floor"], serde_json::Value::Null);
        assert_eq!(summary["embedding_model"], "text-embedding-3-small");
        let report = DoctorReport {
            contradictions: Some(summary),
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains(
                "not run: the embedding model 'text-embedding-3-small' has no measured line-similarity floor"
            ),
            "{out}"
        );
    }

    /// V302: line coverage comes from the daemon's answer and is shown after
    /// the pending count; the floor is the configured model's.
    #[test]
    fn contradiction_summary_carries_line_coverage_from_a_running_daemon() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 3, "failing_pairs": 0, "last_error": null,
            "load_failed": false, "embedding_pending": false,
            "lines_embedded": 812, "lines_eligible": 830,
        }});
        let summary = contradiction_summary(&cfg_with_profile("full"), Some(&daemon), None);
        assert_eq!(summary["lines_embedded"], 812);
        assert_eq!(summary["lines_eligible"], 830);
        assert_eq!(summary["line_floor_missing"], false);
        assert!(summary["line_floor"].as_f64().is_some(), "{summary}");
        let report = DoctorReport {
            contradictions: Some(summary),
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains("3 pairs pending, lines 812/830 embedded"),
            "{out}"
        );
    }

    /// A daemon's own floor answer wins over the config's model.
    #[test]
    fn contradiction_summary_takes_the_line_floor_from_the_daemon() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        // Config: default local model (has a floor). Daemon: a remote one without.
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 2, "failing_pairs": 0, "last_error": null,
            "load_failed": false, "embedding_pending": false,
            "embedding_model": "text-embedding-3-small",
            "line_floor": null, "line_floor_missing": true,
            "lines_embedded": 5, "lines_eligible": 9,
        }});
        let summary = contradiction_summary(&cfg_with_profile("full"), Some(&daemon), None);
        assert_eq!(summary["line_floor_missing"], true, "{summary}");
        assert_eq!(summary["embedding_model"], "text-embedding-3-small");
        assert_eq!(summary["line_floor"], serde_json::Value::Null);
        let report = DoctorReport {
            contradictions: Some(summary),
            ..DoctorReport::default()
        };
        let out = render_human(&report);
        assert!(
            out.contains("2 pairs pending, lines 5/9 embedded, not run: the embedding model 'text-embedding-3-small' has no measured line-similarity floor"),
            "{out}"
        );
        // The other way round: the daemon has a floor, the config does not.
        let mut cfg = cfg_with_profile("full");
        cfg.embeddings = Some(crate::config::EmbeddingsConfig {
            provider: "openai-compatible".to_string(),
            model: "text-embedding-3-small".to_string(),
            endpoint: None,
            api_key_env: None,
            region: None,
            dimensions: None,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        });
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 0, "embedding_model": "granite-x",
            "line_floor": 0.86, "line_floor_missing": false,
        }});
        let summary = contradiction_summary(&cfg, Some(&daemon), None);
        assert_eq!(summary["line_floor_missing"], false, "{summary}");
        assert_eq!(summary["line_floor"], 0.86);
        assert_eq!(summary["embedding_model"], "granite-x");
    }

    /// An older daemon that omits the floor keys leaves the config's answer.
    #[test]
    fn contradiction_summary_falls_back_to_the_config_for_an_older_daemon() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let mut cfg = cfg_with_profile("full");
        cfg.embeddings = Some(crate::config::EmbeddingsConfig {
            provider: "openai-compatible".to_string(),
            model: "text-embedding-3-small".to_string(),
            endpoint: None,
            api_key_env: None,
            region: None,
            dimensions: None,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        });
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 1, "failing_pairs": 0, "last_error": null,
            "load_failed": false, "embedding_pending": false,
        }});
        let summary = contradiction_summary(&cfg, Some(&daemon), None);
        assert_eq!(summary["line_floor_missing"], true, "{summary}");
        assert_eq!(summary["embedding_model"], "text-embedding-3-small");
    }

    /// Off prints no coverage and no floor reason, even with a remote model.
    #[test]
    fn contradiction_summary_off_has_no_floor_reason_with_a_remote_model() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let cfg = GlobalConfig {
            embeddings: Some(crate::config::EmbeddingsConfig {
                provider: "openai-compatible".to_string(),
                model: "text-embedding-3-small".to_string(),
                endpoint: None,
                api_key_env: None,
                region: None,
                dimensions: None,
                background_requests_per_minute: None,
                acceleration: Default::default(),
            }),
            ..GlobalConfig::default()
        };
        let summary = contradiction_summary(&cfg, None, None);
        assert_eq!(summary["line_floor_missing"], false);
        assert_eq!(summary["lines_embedded"], serde_json::Value::Null);
    }

    /// L7/lesson 62: no daemon answered (a direct read, or one that has not
    /// walked yet), so the pending count is unknown - `null`, never `0`.
    #[test]
    fn contradiction_summary_with_no_daemon_answer_leaves_the_count_unknown_not_zero() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let summary = contradiction_summary(&cfg_with_profile("full"), None, None);
        assert_eq!(summary["pending_pairs"], serde_json::Value::Null);
        assert_ne!(summary["pending_pairs"], serde_json::json!(0), "{summary}");
        assert_eq!(summary["failing_pairs"], serde_json::Value::Null);
        assert_eq!(summary["load_failed"], false);
        assert_eq!(summary["embedding_pending"], false);
        assert_eq!(summary["downloaded"], false);
        assert_eq!(
            summary["reason"],
            serde_json::json!("the daemon downloads it on its first pass")
        );
    }

    /// The bug the review round caught: a load failure must not also set the
    /// "not downloaded" reason to `last_error`, since `contradiction_wait_reason`
    /// already renders that error on its own line.
    #[test]
    fn contradiction_summary_a_failed_load_suppresses_the_download_reason() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 1, "failing_pairs": 0,
            "last_error": "contradiction model error: offline",
            "load_failed": true, "embedding_pending": false,
        }});
        let summary = contradiction_summary(&cfg_with_profile("full"), Some(&daemon), None);
        assert_eq!(summary["downloaded"], false);
        assert_eq!(summary["load_failed"], true);
        assert_eq!(summary["last_error"], "contradiction model error: offline");
        assert_eq!(
            summary["reason"],
            serde_json::Value::Null,
            "the wait reason already carries the error; the download reason must not repeat it: {summary}"
        );
    }

    /// A parked batch failure (the model loaded fine; some pairs failed
    /// scoring) is carried through untouched, with no download reason since
    /// a batch failure only happens once the model is downloaded.
    #[test]
    fn contradiction_summary_carries_failing_pairs_through() {
        use crystalline_index::nli::{NliProfile, nli_model};
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        seed_nli_checkpoint(tmp.path(), nli_model(NliProfile::Full).repo);
        let _env = ModelsDirOverride::set(tmp.path());
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 2, "failing_pairs": 2,
            "last_error": "the batch failed", "load_failed": false,
            "embedding_pending": false,
        }});
        let summary = contradiction_summary(&cfg_with_profile("full"), Some(&daemon), None);
        assert_eq!(summary["failing_pairs"], 2);
        assert_eq!(summary["last_error"], "the batch failed");
        assert_eq!(summary["load_failed"], false);
        assert_eq!(summary["downloaded"], true);
        assert_eq!(summary["reason"], serde_json::Value::Null);
    }

    /// The exact combination that produced the doubled-error bug:
    /// `load_failed` must win over a nonzero `failing_pairs` for the download
    /// reason too (it stays suppressed), even though both are set at once -
    /// a stale failing-pairs count left over from before the load broke.
    #[test]
    fn contradiction_summary_load_failed_suppresses_the_reason_even_with_failing_pairs_set() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let _env = ModelsDirOverride::set(tmp.path());
        let daemon = serde_json::json!({ "contradictions": {
            "pending_pairs": 3, "failing_pairs": 2,
            "last_error": "contradiction model error: offline",
            "load_failed": true, "embedding_pending": false,
        }});
        let summary = contradiction_summary(&cfg_with_profile("full"), Some(&daemon), None);
        assert_eq!(summary["load_failed"], true);
        assert_eq!(summary["failing_pairs"], 2);
        assert_eq!(
            summary["reason"],
            serde_json::Value::Null,
            "load_failed suppresses the download reason even with failing pairs parked too: {summary}"
        );
        assert_eq!(summary["last_error"], "contradiction model error: offline");
    }

    /// Plan correction 14, from `contradiction_summary`'s own side: a
    /// checkpoint cached for a model the config does not run (here a retired
    /// one, left by a development build) is listed as stale, and the configured model's own (uncached) state is unaffected.
    #[test]
    fn contradiction_summary_lists_an_unused_cached_checkpoint_as_stale() {
        let _guard = MODELS_DIR_ENV_LOCK.lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let retired = crystalline_index::nli::RETIRED_NLI_REPOS[0];
        seed_nli_checkpoint(tmp.path(), retired);
        let _env = ModelsDirOverride::set(tmp.path());
        let summary = contradiction_summary(&cfg_with_profile("full"), None, None);
        let stale: Vec<&str> = summary["stale_checkpoints"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(stale, vec![retired]);
        assert_eq!(
            summary["downloaded"], false,
            "the configured (full) model itself is not the one that is cached: {summary}"
        );
    }

    /// The temporary file is hidden, so a sync or remote change detection,
    /// which walk every file that is not hidden, never takes a leftover one
    /// for an engram or a change to propose.
    #[test]
    fn write_fix_names_its_temporary_file_as_a_hidden_sibling() {
        let tmp = fix_temp_path(Path::new("/kb/a/dup.md"));
        assert_eq!(tmp.parent(), Some(Path::new("/kb/a")));
        let name = tmp.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with(&format!(".dup.md.doctor-fix.{}.", std::process::id())),
            "{name}"
        );
    }

    /// `--fix` stores LF only: a CRLF file it rewrites leaves no `\r`.
    #[test]
    fn write_fix_writes_lf_over_a_crlf_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dup.md");
        std::fs::write(&file, "old\r\nline\r\n").unwrap();
        write_fix(&file, "old\r\nline\r\n", "new\r\nline\r\n").unwrap();
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(bytes, b"new\nline\n");
    }

    /// The fixed file keeps the original's permissions.
    #[test]
    #[cfg(unix)]
    fn write_fix_keeps_the_original_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dup.md");
        std::fs::write(&file, "old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_fix(&file, "old", "new").unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    /// The fix lands through a sibling file and a rename, so the engram is
    /// never cut short, and it leaves no temporary file behind.
    #[test]
    fn write_fix_replaces_the_file_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dup.md");
        std::fs::write(&file, "old").unwrap();
        write_fix(&file, "old", "new").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("dup.md")]);
    }

    /// A write that lands between doctor's read and its rename wins: the fix
    /// is skipped with a reason and the newer text stays.
    #[test]
    fn write_fix_skips_a_file_that_changed_since_it_was_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dup.md");
        std::fs::write(&file, "changed by someone else").unwrap();
        let err = write_fix(&file, "what doctor read", "collapsed").unwrap_err();
        assert_eq!(err, CHANGED_NOTE);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "changed by someone else"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    // --- 0.20.0's stray second copies ----------------------------------------

    const O_PATH: &str = "conventions/Code Review Standards.md";
    const S_PATH: &str = "conventions/code-review-standards.md";

    /// The engram 0.20.0's overwrite meant to replace, and the copies of it.
    fn review_standards(body: &str, generated_at: &str) -> String {
        format!(
            "---\ntype: engram\ntitle: Code Review Standards\npermalink: conventions/code-review-standards\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\ngenerated:\n  by: human:ada\n  at: {generated_at}\n---\n\n# Code Review Standards\n\n{body}\n"
        )
    }

    const MANIFEST_KB: &str = "---\ntype: manifest\ntitle: kb\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# kb\n\n## Scope\n\n- Everything\n\n## When to Use\n\n- Always\n";

    fn put(root: &Path, rel: &str, text: &str) {
        let abs = root.join(rel);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, text).unwrap();
    }

    /// Set a file's modification time to `secs` after a fixed instant, so
    /// the tests never depend on how fast they write.
    fn set_mtime(root: &Path, rel: &str, secs: u64) {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_000_000 + secs);
        std::fs::File::options()
            .write(true)
            .open(root.join(rel))
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    /// A file domain `kb` holding `files`, indexed with `first` alone when it
    /// is named (so that file is the indexed one) and the rest written after,
    /// then checked by doctor with `fix` and `read_only`. The files' times
    /// follow their order, the first one modified last: [`pair`] lists the
    /// copy first, as 0.20.0 wrote it after the original.
    async fn stray_doctor(
        files: &[(&str, String)],
        first: Option<&str>,
        edit: impl FnOnce(&mut DomainEntry),
        fix: bool,
        read_only: bool,
    ) -> (tempfile::TempDir, DomainDoctor) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("kb");
        put(&root, "MANIFEST.md", MANIFEST_KB);
        for (rel, text) in files.iter().filter(|(rel, _)| Some(*rel) == first) {
            put(&root, rel, text);
        }
        let store = TursoStore::open_in_memory().await.unwrap();
        sync_domain(&store, "kb", &root).await.unwrap();
        for (rel, text) in files.iter().filter(|(rel, _)| Some(*rel) != first) {
            put(&root, rel, text);
        }
        if first.is_none() {
            sync_domain(&store, "kb", &root).await.unwrap();
        }
        for (i, (rel, _)) in files.iter().enumerate() {
            set_mtime(&root, rel, 60 * (files.len() - i) as u64);
        }
        let mut entry = DomainEntry::file(root);
        edit(&mut entry);
        let store_ref: &dyn Store = &store;
        let d = check_domain_checks("kb", &entry, Some(store_ref), None, fix, read_only)
            .await
            .unwrap();
        (dir, d)
    }

    fn pair(s: String, o: String) -> Vec<(&'static str, String)> {
        vec![(S_PATH, s), (O_PATH, o)]
    }

    const OLDER: &str = "2026-09-01T10:00:00+00:00";
    const NEWER: &str = "2026-09-20T10:00:00+00:00";

    #[tokio::test]
    async fn markdown_under_assets_is_not_listed_as_an_unindexed_engram() {
        // The sync keeps `assets/` for attachments: a Markdown file there is
        // never an engram, so it must not show up as one waiting to be synced.
        let files = vec![
            (S_PATH, review_standards("The rule.", NEWER)),
            (
                "assets/notes.md",
                "# Attached notes\n\nNot an engram.\n".to_string(),
            ),
        ];
        let (_dir, d) = stray_doctor(&files, None, |_| {}, false, false).await;
        assert!(d.index_checked);
        assert!(d.unindexed.is_empty(), "{:?}", d.unindexed);
        assert!(d.orphans.is_empty(), "{:?}", d.orphans);
    }

    #[tokio::test]
    async fn a_stray_copy_is_found_and_split_out_of_unindexed() {
        let (_dir, d) = stray_doctor(
            &pair(
                review_standards("The new rule.", NEWER),
                review_standards("The old rule.", OLDER),
            ),
            None,
            |_| {},
            false,
            false,
        )
        .await;
        assert_eq!(d.stray_copies.len(), 1, "{:?}", d.stray_copies);
        let s = &d.stray_copies[0];
        assert_eq!(
            (s.path.as_str(), s.original.as_str(), s.permalink.as_str()),
            (S_PATH, O_PATH, "conventions/code-review-standards")
        );
        assert!(s.newer && !s.same_text && s.fixable && !s.fixed, "{s:?}");
        assert!(
            !d.unindexed.iter().any(|p| p == S_PATH || p == O_PATH),
            "{:?}",
            d.unindexed
        );
        let report = DoctorReport {
            domains: vec![d],
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 1);
        let out = render_human(&report);
        assert!(
            out.contains("  [problem] conventions/code-review-standards.md is a second copy of conventions/Code Review Standards.md, left by an overwrite in 0.20.0. It has the newer text, rerun with --fix to move it into conventions/Code Review Standards.md and delete the copy"),
            "{out}"
        );
        let json = serde_json::to_value(&report).unwrap();
        assert!(json["domains"][0]["stray_copies"].is_array(), "{json}");
    }

    #[tokio::test]
    async fn a_stray_copy_in_a_capitalized_folder_is_found() {
        let text = |body: &str, at: &str| {
            review_standards(body, at).replace(
                "permalink: conventions/code-review-standards",
                "permalink: team-notes/code-review-standards",
            )
        };
        let (_dir, d) = stray_doctor(
            &[
                (
                    "Team Notes/code-review-standards.md",
                    text("The new rule.", NEWER),
                ),
                (
                    "Team Notes/Code Review Standards.md",
                    text("The old rule.", OLDER),
                ),
            ],
            None,
            |_| {},
            false,
            false,
        )
        .await;
        assert_eq!(d.stray_copies.len(), 1, "{:?}", d.stray_copies);
        assert_eq!(
            d.stray_copies[0].path,
            "Team Notes/code-review-standards.md"
        );
        assert_eq!(
            d.stray_copies[0].original,
            "Team Notes/Code Review Standards.md"
        );
    }

    #[tokio::test]
    async fn a_duplicate_permalink_without_the_permalink_file_name_is_not_a_stray_copy() {
        let (_dir, d) = stray_doctor(
            &[
                ("conventions/Review.md", review_standards("One.", NEWER)),
                ("conventions/Standards.md", review_standards("Two.", OLDER)),
            ],
            None,
            |_| {},
            false,
            false,
        )
        .await;
        assert!(d.stray_copies.is_empty(), "{:?}", d.stray_copies);
    }

    #[tokio::test]
    async fn a_stray_copy_is_found_when_it_is_the_indexed_one() {
        let (_dir, d) = stray_doctor(
            &pair(
                review_standards("The new rule.", NEWER),
                review_standards("The old rule.", OLDER),
            ),
            Some(S_PATH),
            |_| {},
            false,
            false,
        )
        .await;
        assert_eq!(d.stray_copies.len(), 1, "{:?}", d.stray_copies);
        assert_eq!(d.stray_copies[0].path, S_PATH);
        assert!(
            !d.unindexed.iter().any(|p| p == O_PATH),
            "{:?}",
            d.unindexed
        );
    }

    #[tokio::test]
    async fn fix_deletes_an_identical_stray_copy() {
        // Equal apart from `generated`.
        let (dir, d) = stray_doctor(
            &pair(
                review_standards("The rule.", NEWER),
                review_standards("The rule.", OLDER),
            ),
            None,
            |_| {},
            true,
            false,
        )
        .await;
        let s = &d.stray_copies[0];
        assert!(s.same_text && s.fixed, "{s:?}");
        let root = dir.path().join("kb");
        assert!(!root.join(S_PATH).exists());
        assert_eq!(
            std::fs::read_to_string(root.join(O_PATH)).unwrap(),
            review_standards("The rule.", OLDER),
            "the original is untouched"
        );
        let out = render_human(&DoctorReport {
            domains: vec![d.clone()],
            ..DoctorReport::default()
        });
        assert!(
            out.contains("  fixed conventions/code-review-standards.md: deleted, it had the same text as conventions/Code Review Standards.md"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn fix_moves_the_newer_text_into_the_original_and_deletes_the_copy() {
        // The original is the indexed file, so nothing is left for a sync;
        // the other way round is `fix_of_an_indexed_copy_sends_the_engram_to_sync`.
        let newer = review_standards("The new rule.", NEWER);
        let (dir, d) = stray_doctor(
            &pair(newer.clone(), review_standards("The old rule.", OLDER)),
            Some(O_PATH),
            |_| {},
            true,
            false,
        )
        .await;
        assert!(d.stray_copies[0].fixed, "{:?}", d.stray_copies);
        let root = dir.path().join("kb");
        assert!(!root.join(S_PATH).exists(), "the copy is gone");
        assert_eq!(
            std::fs::read_to_string(root.join(O_PATH)).unwrap(),
            newer,
            "the file name stays, and so does the permalink"
        );
        let report = DoctorReport {
            domains: vec![d],
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 0);
        assert!(
            render_human(&report).contains("  fixed conventions/Code Review Standards.md: took the newer text from conventions/code-review-standards.md and deleted the copy"),
        );
    }

    #[tokio::test]
    async fn fix_leaves_a_stray_copy_when_the_original_is_newer() {
        // The original changed after the copy; and, Review Focus 5, a pair
        // written at the same instant with different text is not "newer".
        for (s_at, o_at) in [(OLDER, NEWER), (NEWER, NEWER)] {
            let original = review_standards("The old rule, edited.", o_at);
            let (dir, d) = stray_doctor(
                &pair(review_standards("The new rule.", s_at), original.clone()),
                None,
                |_| {},
                true,
                false,
            )
            .await;
            let s = &d.stray_copies[0];
            assert!(!s.newer && !s.fixable && !s.fixed, "{s_at} {o_at}: {s:?}");
            let root = dir.path().join("kb");
            assert!(root.join(S_PATH).exists());
            assert_eq!(
                std::fs::read_to_string(root.join(O_PATH)).unwrap(),
                original
            );
            let out = render_human(&DoctorReport {
                domains: vec![d.clone()],
                ..DoctorReport::default()
            });
            assert!(
                out.contains("  [problem] conventions/code-review-standards.md is a second copy of conventions/Code Review Standards.md, left by an overwrite in 0.20.0. conventions/Code Review Standards.md changed after it: compare the two, keep the right text in conventions/Code Review Standards.md and delete the copy"),
                "{out}"
            );
        }
    }

    #[tokio::test]
    async fn fix_leaves_a_stray_copy_in_a_reviewing_domain() {
        let (dir, d) = stray_doctor(
            &pair(
                review_standards("The new rule.", NEWER),
                review_standards("The old rule.", OLDER),
            ),
            None,
            |entry| entry.review = Some(crystalline_core::config::ReviewMode::Overlay),
            true,
            false,
        )
        .await;
        let s = &d.stray_copies[0];
        assert!(!s.fixed && !s.fixable, "{s:?}");
        assert_eq!(s.note.as_deref(), Some(REVIEWED_NOTE));
        assert!(dir.path().join("kb").join(S_PATH).exists());
        let out = render_human(&DoctorReport {
            domains: vec![d.clone()],
            ..DoctorReport::default()
        });
        assert!(
            out.contains("  [problem] conventions/code-review-standards.md is a second copy of conventions/Code Review Standards.md, left by an overwrite in 0.20.0. This domain reviews changes, so --fix leaves it: fix it in the repository"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn fix_leaves_a_stray_copy_on_a_read_only_instance() {
        let (dir, d) = stray_doctor(
            &pair(
                review_standards("The new rule.", NEWER),
                review_standards("The old rule.", OLDER),
            ),
            None,
            |_| {},
            true,
            true,
        )
        .await;
        let s = &d.stray_copies[0];
        assert!(!s.fixed, "{s:?}");
        assert_eq!(s.note.as_deref(), Some(READ_ONLY_NOTE));
        assert!(dir.path().join("kb").join(S_PATH).exists());
        let out = render_human(&DoctorReport {
            domains: vec![d.clone()],
            ..DoctorReport::default()
        });
        assert!(
            out.contains("  [problem] conventions/code-review-standards.md is a second copy of conventions/Code Review Standards.md, left by an overwrite in 0.20.0. This instance is read-only, so --fix leaves it"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn fix_drops_the_adopt_when_the_original_changes_during_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("kb");
        let original = review_standards("The old rule.", OLDER);
        put(&root, O_PATH, &original);
        put(&root, S_PATH, &review_standards("The new rule.", NEWER));
        set_mtime(&root, O_PATH, 60);
        set_mtime(&root, S_PATH, 120);
        let pairs = stray_pairs(&root);
        assert_eq!(pairs.len(), 1);
        // Somebody writes the original between doctor's read and its fix.
        let edited = review_standards("Edited meanwhile.", OLDER);
        std::fs::write(root.join(O_PATH), &edited).unwrap();
        let s = settle_stray(&root, &pairs[0], false, None, true);
        assert!(!s.fixed, "{s:?}");
        assert_eq!(s.note.as_deref(), Some(CHANGED_NOTE));
        assert_eq!(std::fs::read_to_string(root.join(O_PATH)).unwrap(), edited);
        assert!(root.join(S_PATH).exists(), "nothing deleted");
        let out = render_human(&DoctorReport {
            domains: vec![DomainDoctor {
                path_exists: true,
                manifest_present: true,
                stray_copies: vec![s],
                ..DomainDoctor::default()
            }],
            ..DoctorReport::default()
        });
        assert!(
            out.contains(&format!(
                "  [problem] conventions/code-review-standards.md is a second copy of conventions/Code Review Standards.md, left by an overwrite in 0.20.0. {CHANGED_NOTE}"
            )),
            "{out}"
        );
    }

    #[tokio::test]
    async fn fix_leaves_a_stray_pair_alone_in_a_locked_domain_and_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("kb");
        let original = review_standards("The old rule.", OLDER);
        let stray = review_standards("The new rule.", NEWER);
        put(&root, O_PATH, &original);
        put(&root, S_PATH, &stray);
        set_mtime(&root, O_PATH, 60);
        set_mtime(&root, S_PATH, 120);
        let pairs = stray_pairs(&root);
        assert_eq!(pairs.len(), 1);
        let sentence = crystalline_service::engine::read_only_sentence("kb");
        let s = settle_stray(&root, &pairs[0], false, Some(&sentence), true);
        assert!(!s.fixed, "{s:?}");
        assert_eq!(s.note.as_deref(), Some(sentence.as_str()), "{s:?}");
        assert_eq!(
            std::fs::read_to_string(root.join(O_PATH)).unwrap(),
            original
        );
        assert_eq!(std::fs::read_to_string(root.join(S_PATH)).unwrap(), stray);
    }

    /// A pending switch keeps the engrams under `reflections/` engrams, as a
    /// share takes them, so a stray pair there is found; once the switch is
    /// in effect, the folder is the Reflection's and nothing there is.
    #[test]
    fn a_pending_switch_keeps_stray_copies_under_reflections_in_view() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("kb");
        put(
            &root,
            "MANIFEST.md",
            &MANIFEST_KB.replacen("---\n\n", "reflection: on\n---\n\n", 1),
        );
        let original = format!("reflections/{O_PATH}");
        let stray = format!("reflections/{S_PATH}");
        put(&root, &original, &review_standards("The old rule.", OLDER));
        put(&root, &stray, &review_standards("The new rule.", NEWER));
        let pairs = stray_pairs(&root);
        assert_eq!(pairs.len(), 1, "{pairs:?}");
        assert_eq!(pairs[0].stray.rel, stray);

        // The engrams moved out and a page with an id line in their place:
        // the switch is in effect, and the folder holds no engram.
        std::fs::remove_dir_all(root.join("reflections")).unwrap();
        put(
            &root,
            "reflections/guide.md",
            "# Guide\n\n## One\n<!-- r:aaaa1111 -->\n\nText.\n",
        );
        assert!(stray_pairs(&root).is_empty());
    }

    #[tokio::test]
    async fn fix_runs_in_a_team_domain_and_leaves_local_changes() {
        use crystalline_remote::changes::{LocalChange, detect_local_changes_against};
        use crystalline_remote::state::BaseStamp;
        let newer = review_standards("The new rule.", NEWER);
        let older = review_standards("The old rule.", OLDER);
        let (dir, d) = stray_doctor(
            &pair(newer.clone(), older.clone()),
            None,
            |entry| {
                entry.origin = Some(OriginConfig {
                    repo: "acme/kb".to_string(),
                    path: None,
                    branch: None,
                    poll_secs: None,
                })
            },
            true,
            false,
        )
        .await;
        assert!(d.stray_copies[0].fixed, "{:?}", d.stray_copies);
        let root = dir.path().join("kb");
        let stamp = |text: &str| BaseStamp {
            sha256: crate::receipt::sha256_hex(text.as_bytes()),
            size: text.len() as u64,
        };
        let base: BTreeMap<String, BaseStamp> = [
            ("MANIFEST.md".to_string(), stamp(MANIFEST_KB)),
            (O_PATH.to_string(), stamp(&older)),
            (S_PATH.to_string(), stamp(&newer)),
        ]
        .into_iter()
        .collect();
        // The mode in effect, as a share takes it.
        let state = tempfile::tempdir().unwrap();
        let mode = crystalline_index::reflection_mode(&root, std::iter::empty::<&str>());
        let mut changes: Vec<String> =
            detect_local_changes_against(&root, &base, state.path(), mode)
                .unwrap()
                .changes
                .iter()
                .map(|change| match change {
                    LocalChange::Modified { path, .. } => format!("modified {path}"),
                    LocalChange::Deleted { path } => format!("deleted {path}"),
                    LocalChange::Added { path, .. } => format!("added {path}"),
                })
                .collect();
        changes.sort();
        assert_eq!(
            changes,
            vec![format!("deleted {S_PATH}"), format!("modified {O_PATH}")],
            "ordinary local changes for the next share"
        );
    }

    #[tokio::test]
    async fn fix_leaves_a_stray_copy_that_changes_during_the_run() {
        // Both fixes: the identical delete and the adopt, where the copy is
        // the file a write by title lands on while it is the indexed one.
        for original_body in ["The rule.", "The old rule."] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("kb");
            put(&root, O_PATH, &review_standards(original_body, OLDER));
            put(&root, S_PATH, &review_standards("The rule.", NEWER));
            set_mtime(&root, O_PATH, 60);
            set_mtime(&root, S_PATH, 120);
            let pairs = stray_pairs(&root);
            assert_eq!(pairs.len(), 1);
            // Somebody writes the copy between doctor's read and its delete.
            let edited = review_standards("Written meanwhile.", NEWER);
            std::fs::write(root.join(S_PATH), &edited).unwrap();
            let s = settle_stray(&root, &pairs[0], false, None, true);
            assert!(!s.fixed, "{original_body}: {s:?}");
            assert_eq!(
                std::fs::read_to_string(root.join(S_PATH)).unwrap(),
                edited,
                "{original_body}: the new text survives"
            );
            if s.same_text {
                assert_eq!(s.note.as_deref(), Some(CHANGED_NOTE));
                assert_eq!(
                    std::fs::read_to_string(root.join(O_PATH)).unwrap(),
                    review_standards(original_body, OLDER),
                    "the identical delete writes nothing"
                );
            } else {
                // The adopt already wrote the original: the note says so.
                assert_eq!(
                    s.note.as_deref(),
                    Some(
                        "conventions/Code Review Standards.md now has the text of the copy. The copy changed while doctor ran, so --fix kept it: run doctor again"
                    )
                );
                assert_eq!(
                    std::fs::read_to_string(root.join(O_PATH)).unwrap(),
                    review_standards("The rule.", NEWER)
                );
            }
        }
    }

    #[tokio::test]
    async fn fix_leaves_a_stray_copy_when_the_original_was_edited_by_hand_after_it() {
        // An editor leaves `generated.at` as it was, so by the stamps alone
        // the copy is newer; the original's file time says it changed after.
        let copy = review_standards("The new rule.", NEWER);
        let original = review_standards("The old rule, edited by hand.", OLDER);
        let (dir, d) = stray_doctor(
            &[(O_PATH, original.clone()), (S_PATH, copy.clone())],
            None,
            |_| {},
            true,
            false,
        )
        .await;
        let s = &d.stray_copies[0];
        assert!(!s.newer && !s.fixable && !s.fixed, "{s:?}");
        let root = dir.path().join("kb");
        assert_eq!(
            std::fs::read_to_string(root.join(O_PATH)).unwrap(),
            original
        );
        assert_eq!(std::fs::read_to_string(root.join(S_PATH)).unwrap(), copy);
        let out = render_human(&DoctorReport {
            domains: vec![d.clone()],
            ..DoctorReport::default()
        });
        assert!(
            out.contains("  [problem] conventions/code-review-standards.md is a second copy of conventions/Code Review Standards.md, left by an overwrite in 0.20.0. conventions/Code Review Standards.md changed after it: compare the two, keep the right text in conventions/Code Review Standards.md and delete the copy"),
            "{out}"
        );
    }

    /// An engram in `notes` with its own title and permalink.
    fn note(title: &str, permalink: &str, body: &str, generated_at: &str) -> String {
        format!(
            "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\ngenerated:\n  by: human:ada\n  at: {generated_at}\n---\n\n# {title}\n\n{body}\n"
        )
    }

    #[tokio::test]
    async fn fix_leaves_two_files_that_only_share_a_permalink() {
        // Copied by hand and retitled, the permalink left as it was; an agent
        // then edited notes/meeting, so meeting.md is stamped and modified
        // last. Not an overwrite from 0.20.0: reported, never touched.
        let meeting = note("Meeting", "notes/meeting", "The agenda.", NEWER);
        let september = note(
            "Meeting 2026-09",
            "notes/meeting",
            "The September notes.",
            OLDER,
        );
        let (dir, d) = stray_doctor(
            &[
                ("notes/meeting.md", meeting.clone()),
                ("notes/Meeting 2026-09.md", september.clone()),
            ],
            None,
            |_| {},
            true,
            false,
        )
        .await;
        assert_eq!(d.stray_copies.len(), 1, "{:?}", d.stray_copies);
        let s = &d.stray_copies[0];
        assert!(!s.from_overwrite && !s.fixable && !s.fixed, "{s:?}");
        let root = dir.path().join("kb");
        assert_eq!(
            std::fs::read_to_string(root.join("notes/meeting.md")).unwrap(),
            meeting
        );
        assert_eq!(
            std::fs::read_to_string(root.join("notes/Meeting 2026-09.md")).unwrap(),
            september
        );
        let report = DoctorReport {
            domains: vec![d.clone()],
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 1);
        let out = render_human(&report);
        assert!(
            out.contains("  [problem] notes/meeting.md and notes/Meeting 2026-09.md both use the permalink notes/meeting, so only one of them can be indexed. They are not a copy left by 0.20.0, so --fix leaves them: give one of them its own permalink"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn fix_of_an_indexed_copy_sends_the_engram_to_sync() {
        // The copy was the indexed file: after the fix its row is an orphan
        // (removed in the same run) and the engram's own file is not indexed
        // yet, which doctor must say instead of "ok".
        let newer = review_standards("The new rule.", NEWER);
        let (dir, d) = stray_doctor(
            &pair(newer.clone(), review_standards("The old rule.", OLDER)),
            Some(S_PATH),
            |_| {},
            true,
            false,
        )
        .await;
        assert!(d.stray_copies[0].fixed, "{:?}", d.stray_copies);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("kb").join(O_PATH)).unwrap(),
            newer
        );
        assert_eq!(d.unindexed, vec![O_PATH.to_string()]);
        assert_eq!(
            (d.orphans.clone(), d.orphans_removed),
            (vec![S_PATH.to_string()], 1)
        );
        let report = DoctorReport {
            domains: vec![d],
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 1);
        assert!(
            render_human(&report)
                .contains("  [problem] 1 file not indexed yet, run: crystalline sync --domain kb"),
        );
    }

    #[tokio::test]
    async fn one_permalink_in_two_folders_is_not_a_stray_copy() {
        let (_dir, d) = stray_doctor(
            &[
                (
                    "drafts/code-review-standards.md",
                    review_standards("New.", NEWER),
                ),
                (
                    "conventions/Code Review Standards.md",
                    review_standards("Old.", OLDER),
                ),
            ],
            None,
            |_| {},
            false,
            false,
        )
        .await;
        assert!(d.stray_copies.is_empty(), "{:?}", d.stray_copies);
    }

    #[tokio::test]
    async fn three_files_with_one_permalink_are_only_reported() {
        let files = vec![
            (S_PATH, review_standards("The new rule.", NEWER)),
            (O_PATH, review_standards("The old rule.", OLDER)),
            ("conventions/Review.md", review_standards("A third.", OLDER)),
        ];
        let (dir, d) = stray_doctor(&files, None, |_| {}, true, false).await;
        assert!(d.stray_copies.is_empty(), "{:?}", d.stray_copies);
        let root = dir.path().join("kb");
        for (rel, text) in &files {
            assert_eq!(
                &std::fs::read_to_string(root.join(rel)).unwrap(),
                text,
                "{rel}"
            );
        }
        assert_eq!(
            d.unindexed.len(),
            2,
            "sync indexes one of the three: {:?}",
            d.unindexed
        );
    }

    #[tokio::test]
    async fn a_stray_copy_without_a_permalink_key_is_found() {
        // The index gives a file without the key the slug of its path.
        let copy = review_standards("The new rule.", NEWER)
            .replace("permalink: conventions/code-review-standards\n", "");
        let (_dir, d) = stray_doctor(
            &pair(copy, review_standards("The old rule.", OLDER)),
            None,
            |_| {},
            false,
            false,
        )
        .await;
        assert_eq!(d.stray_copies.len(), 1, "{:?}", d.stray_copies);
        let s = &d.stray_copies[0];
        assert_eq!((s.path.as_str(), s.original.as_str()), (S_PATH, O_PATH));
        assert!(s.from_overwrite && s.newer && s.fixable, "{s:?}");
    }

    /// The refusal names the folder `--fix` looks at, so it is true for an
    /// MSI installed to another folder too.
    #[test]
    fn the_fix_refusal_names_the_folder_it_looks_at() {
        assert_eq!(
            NOT_THE_MSI_BINARY,
            r"this crystalline is not in Program Files\Crystalline\bin, so --fix registers no task for it. Install the MSI"
        );
    }

    // Windows paths, so only the windows-latest leg runs it.
    #[cfg(windows)]
    #[test]
    fn the_task_concerns_only_an_msi_install_or_a_machine_with_claude_desktop() {
        let pf = [std::path::PathBuf::from(r"C:\Program Files")];
        let msi = std::path::Path::new(r"C:\Program Files\Crystalline\bin\crystalline.exe");
        let dev = std::path::Path::new(r"C:\src\crystalline\target\debug\crystalline.exe");
        assert!(task_concerns_this_machine(msi, &pf, false));
        assert!(
            !task_concerns_this_machine(dev, &pf, false),
            "a test or zip binary without Desktop"
        );
        assert!(
            task_concerns_this_machine(dev, &pf, true),
            "Desktop is there, so the report matters"
        );
    }

    #[test]
    fn doctor_says_a_task_another_user_owns_does_not_run_for_this_user() {
        assert_eq!(
            task_finding(None, None, r"WORK\ada", None),
            TaskFinding::Missing
        );
        let group = r"<Principal id='Author'><GroupId>S-1-5-32-545</GroupId></Principal>";
        assert_eq!(
            task_finding(Some(r"\Crystalline\Daemon"), Some(group), r"WORK\ada", None),
            TaskFinding::Ready(r"\Crystalline\Daemon".to_string())
        );
        let mine = r"<Principal id='Author'><UserId>work\ADA</UserId></Principal>";
        assert_eq!(
            task_finding(
                Some(r"\Crystalline Daemon for ada"),
                Some(mine),
                r"WORK\ada",
                None
            ),
            TaskFinding::Ready(r"\Crystalline Daemon for ada".to_string()),
            "account names compare without case"
        );
        let other = r"<Principal id='Author'><UserId>WORK\bob</UserId></Principal>";
        assert_eq!(
            task_finding(Some(r"\Crystalline\Daemon"), Some(other), r"WORK\ada", None),
            TaskFinding::ForOthers(r"\Crystalline\Daemon".to_string())
        );
    }

    /// The definitions this binary registers, read back as Task Scheduler
    /// prints them (indented, with the account in the trigger as well).
    #[test]
    fn doctor_reads_the_principal_of_a_definition_as_schtasks_prints_it() {
        use crystalline_service::daemon_task::{TaskPrincipal, task_xml};
        let exe = std::path::Path::new(r"C:\Program Files\Crystalline\bin\crystalline.exe");
        let machine = task_xml(exe, &TaskPrincipal::AllUsers);
        assert_eq!(
            task_finding(
                Some(r"\Crystalline\Daemon"),
                Some(&machine),
                r"WORK\ada",
                None
            ),
            TaskFinding::Ready(r"\Crystalline\Daemon".to_string())
        );
        let own = task_xml(
            exe,
            &TaskPrincipal::User {
                account: r"WORK\ada".to_string(),
            },
        );
        assert_eq!(
            task_finding(Some(r"\Crystalline\Daemon"), Some(&own), r"WORK\ada", None),
            TaskFinding::Ready(r"\Crystalline\Daemon".to_string())
        );
        assert_eq!(
            task_finding(Some(r"\Crystalline\Daemon"), Some(&own), r"WORK\bob", None),
            TaskFinding::ForOthers(r"\Crystalline\Daemon".to_string())
        );
        let spaced = "<Principals>\r\n  <Principal id=\"Author\">\r\n    <UserId>\r\n      WORK\\ada\r\n    </UserId>\r\n  </Principal>\r\n</Principals>";
        assert_eq!(
            task_finding(
                Some(r"\Crystalline\Daemon"),
                Some(spaced),
                r"WORK\ada",
                None
            ),
            TaskFinding::Ready(r"\Crystalline\Daemon".to_string()),
            "the account is read without the space around it"
        );
    }

    /// Only the principal decides who a task runs for. An account named in
    /// the logon trigger only says when it starts.
    #[test]
    fn an_account_in_the_trigger_alone_does_not_make_the_task_run_for_this_user() {
        let xml = r"<Task><Triggers><LogonTrigger><UserId>WORK\ada</UserId></LogonTrigger></Triggers><Principals><Principal id='Author'><UserId>WORK\bob</UserId></Principal></Principals></Task>";
        assert_eq!(
            task_finding(Some(r"\Crystalline\Daemon"), Some(xml), r"WORK\ada", None),
            TaskFinding::ForOthers(r"\Crystalline\Daemon".to_string())
        );
    }

    /// A name with letters outside ASCII compares without case too, and an
    /// account without its domain half still names the same user.
    #[test]
    fn doctor_compares_any_account_name_without_case_and_without_a_missing_domain() {
        let upper = "<Principal><UserId>WORK\\\u{dc}LKER</UserId></Principal>";
        assert_eq!(
            task_finding(
                Some(r"\Crystalline\Daemon"),
                Some(upper),
                "WORK\\\u{fc}lker",
                None
            ),
            TaskFinding::Ready(r"\Crystalline\Daemon".to_string())
        );
        let bare = "<Principal><UserId>ada</UserId></Principal>";
        assert_eq!(
            task_finding(Some(r"\Crystalline\Daemon"), Some(bare), r"WORK\ada", None),
            TaskFinding::Ready(r"\Crystalline\Daemon".to_string())
        );
        let elsewhere = "<Principal><UserId>HOME\\ada</UserId></Principal>";
        assert_eq!(
            task_finding(
                Some(r"\Crystalline\Daemon"),
                Some(elsewhere),
                r"WORK\ada",
                None
            ),
            TaskFinding::ForOthers(r"\Crystalline\Daemon".to_string()),
            "two domains are two accounts"
        );
    }

    /// The task under this user's own name is theirs even when its account
    /// does not read back as text this binary can compare: a name outside
    /// ASCII that the output decoding mangled, a SID, or no definition at
    /// all. Only `doctor --fix` run by this user registers that name.
    #[test]
    fn this_users_own_task_counts_when_its_account_does_not_read_back() {
        let own = crystalline_service::daemon_task::user_task_name("ada", ADA_SID);
        let mangled = "<Principal><UserId>WORK\\\u{fffd}\u{fffd}da</UserId></Principal>";
        let sid =
            "<Principal><UserId>S-1-5-21-1004336348-1177238915-682003330-1001</UserId></Principal>";
        let unreadable = "\u{fffd}\u{fffd}\u{fffd}";
        for xml in [Some(mangled), Some(sid), Some(unreadable), None] {
            assert_eq!(
                task_finding(Some(own.as_str()), xml, r"WORK\ada", Some(ADA_SID)),
                TaskFinding::Ready(own.clone()),
                "{xml:?}"
            );
        }
        assert_eq!(
            task_finding(
                Some(r"\Crystalline\Daemon"),
                Some(mangled),
                r"WORK\ada",
                None
            ),
            TaskFinding::ForOthers(r"\Crystalline\Daemon".to_string()),
            "the machine name carries no user, so its account must match"
        );
        let group = "<Principal><GroupId>S-1-5-32-545</GroupId></Principal>";
        assert_eq!(
            task_finding(Some(own.as_str()), Some(group), r"WORK\ada", Some(ADA_SID)),
            TaskFinding::Ready(own.clone())
        );
    }

    const ADA_SID: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";

    /// A refused delete of the old task, after the new one was registered,
    /// is said with its reason and is a fix that did not finish.
    #[test]
    fn a_refused_removal_of_the_old_task_is_said_and_counts_as_a_problem() {
        let old = crystalline_service::daemon_task::legacy_user_task_name("ada");
        let new = crystalline_service::daemon_task::user_task_name("ada", ADA_SID);
        let report = DoctorReport {
            daemon_task: Some(TaskDoctor {
                finding: Some(TaskFinding::Ready(old.clone())),
                old_name: Some(old.clone()),
                registered_now: Some(new.clone()),
                old_refused: Some("ERROR: Access is denied.".to_string()),
                ..TaskDoctor::default()
            }),
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 1);
        let out = render_human(&report);
        assert!(
            out.contains(&format!("  registered the task {new} for this user\n")),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "  [problem] --fix could not remove the task {old}, which has the name from Crystalline 0.24.0 (ERROR: Access is denied.)\n"
            )),
            "{out}"
        );
        assert!(!out.contains("[warning] the task"), "{out}");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["daemon_task"]["old_refused"],
            serde_json::json!("ERROR: Access is denied.")
        );
    }

    /// Beside a ready machine task, which every bridge finds first, the old
    /// per-user task is only removed. Without one it is moved to the name
    /// with the SID.
    #[test]
    fn beside_a_ready_machine_task_fix_only_removes_the_old_task() {
        use crystalline_service::daemon_task::MACHINE_TASK_NAME;
        let old = crystalline_service::daemon_task::legacy_user_task_name("ada");
        let doctor = |finding: TaskFinding, old_name: Option<&str>| TaskDoctor {
            finding: Some(finding),
            old_name: old_name.map(str::to_string),
            ..TaskDoctor::default()
        };
        let machine = TaskFinding::Ready(MACHINE_TASK_NAME.to_string());
        assert_eq!(
            task_fix(&doctor(machine.clone(), Some(&old)), TaskRepair::Nothing),
            TaskFix::RemoveOld
        );
        assert_eq!(
            task_fix(&doctor(machine.clone(), None), TaskRepair::Nothing),
            TaskFix::Nothing
        );
        assert_eq!(
            task_fix(
                &doctor(TaskFinding::Ready(old.clone()), Some(&old)),
                TaskRepair::Nothing
            ),
            TaskFix::Register,
            "no machine task: the old one is moved"
        );
        assert_eq!(
            task_fix(&doctor(TaskFinding::Missing, None), TaskRepair::Register),
            TaskFix::Register
        );
        assert_eq!(
            task_fix(
                &doctor(machine.clone(), Some(&old)),
                TaskRepair::Administrator
            ),
            TaskFix::Nothing,
            "a broken machine task is for an administrator"
        );

        let report = DoctorReport {
            daemon_task: Some(TaskDoctor {
                moved_old: Some(old.clone()),
                ..doctor(machine, Some(&old))
            }),
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 0);
        let out = render_human(&report);
        assert!(
            out.contains(&format!("  ok ({MACHINE_TASK_NAME})\n")),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "  removed the task {old}, which had the name from Crystalline 0.24.0\n"
            )),
            "{out}"
        );
        assert!(!out.contains("registered the task"), "{out}");
        assert!(!out.contains("[warning]"), "{out}");

        let before = DoctorReport {
            daemon_task: Some(doctor(
                TaskFinding::Ready(MACHINE_TASK_NAME.to_string()),
                Some(&old),
            )),
            ..DoctorReport::default()
        };
        let out = render_human(&before);
        assert!(
            out.contains(&format!(
                "  [warning] the task {old} has the name from Crystalline 0.24.0. The task {MACHINE_TASK_NAME} starts the daemon for this user, so run crystalline doctor --fix to remove it\n"
            )),
            "{out}"
        );
    }

    /// This user's own task under the name with the SID is ready and the
    /// 0.24.0-named one is still there (Task Scheduler refused its delete
    /// last time). It is only a leftover: `--fix` removes it, which needs no
    /// MSI binary, and registers nothing.
    #[test]
    fn beside_this_users_ready_task_fix_only_removes_the_old_task() {
        const OWN: &str = r"\Crystalline Daemon for ada (S-1-5-21-1-2-3-1001)";
        let old = crystalline_service::daemon_task::legacy_user_task_name("ada");
        let report = TaskDoctor {
            finding: Some(TaskFinding::Ready(OWN.to_string())),
            old_name: Some(old.clone()),
            ..TaskDoctor::default()
        };
        assert_eq!(task_fix(&report, TaskRepair::Nothing), TaskFix::RemoveOld);
        assert_eq!(
            task_fix(
                &TaskDoctor {
                    finding: Some(TaskFinding::Ready(old.to_uppercase())),
                    ..report.clone()
                },
                TaskRepair::Nothing
            ),
            TaskFix::Register,
            "the old task itself is the ready one: it is moved, in any case"
        );

        let out = render_human(&DoctorReport {
            daemon_task: Some(report),
            ..DoctorReport::default()
        });
        assert!(
            out.contains(&format!(
                "  [warning] the task {old} has the name from Crystalline 0.24.0. The task {OWN} starts the daemon for this user, so run crystalline doctor --fix to remove it\n"
            )),
            "{out}"
        );
    }

    /// Each fix reaches exactly its Task Scheduler call: `RemoveOld` only the
    /// removal, `Register` only the registration (which moves the old task
    /// itself), and neither for `Nothing` or a binary the MSI did not install.
    #[test]
    fn each_task_fix_makes_exactly_its_own_call() {
        use crystalline_service::daemon_task::Moved;
        const OWN: &str = r"\Crystalline Daemon for ada (S-1-5-21-1-2-3-1001)";
        let old = crystalline_service::daemon_task::legacy_user_task_name("ada");

        let mut report = TaskDoctor {
            old_name: Some(old.clone()),
            ..TaskDoctor::default()
        };
        apply_task_fix(
            &mut report,
            TaskFix::RemoveOld,
            false,
            || Moved::Removed(old.clone()),
            || panic!("RemoveOld registers nothing"),
        );
        assert_eq!(report.moved_old.as_deref(), Some(old.as_str()));
        assert!(report.registered_now.is_none() && report.error.is_none());

        let mut report = TaskDoctor::default();
        apply_task_fix(
            &mut report,
            TaskFix::Register,
            true,
            || panic!("Register never calls the bare removal"),
            || {
                Ok((
                    OWN.to_string(),
                    Moved::Refused {
                        task: old.clone(),
                        why: "ERROR: Access is denied.".to_string(),
                    },
                ))
            },
        );
        assert_eq!(report.registered_now.as_deref(), Some(OWN));
        assert_eq!(report.old_name.as_deref(), Some(old.as_str()));
        assert_eq!(
            report.old_refused.as_deref(),
            Some("ERROR: Access is denied.")
        );

        let mut report = TaskDoctor::default();
        apply_task_fix(
            &mut report,
            TaskFix::Register,
            false,
            || panic!("not the MSI binary: no call"),
            || panic!("not the MSI binary: no call"),
        );
        assert_eq!(report.error.as_deref(), Some(NOT_THE_MSI_BINARY));

        apply_task_fix(
            &mut TaskDoctor::default(),
            TaskFix::Nothing,
            true,
            || panic!("nothing to do"),
            || panic!("nothing to do"),
        );
    }

    /// A lock nobody held at the diagnosis that somebody took before `--fix`
    /// reached it is a daemon that started meanwhile: nothing is removed,
    /// and the findings read as recovered rather than as removed.
    #[test]
    fn a_lock_taken_after_the_diagnosis_removes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let info = tmp.path().join("service.json");
        let sock = tmp.path().join("service.sock");
        std::fs::write(&info, b"{\"pid\":1}").unwrap();
        std::fs::write(&sock, b"").unwrap();
        let mut s = ServiceDoctor {
            lock_present: true,
            lock_stale: true,
            socket_present: true,
            socket_orphaned: true,
            ..ServiceDoctor::default()
        };
        remove_stale_service_files(&mut s, None, &info, &sock);
        assert!(!s.lock_stale, "recovered, not stale");
        assert!(!s.socket_orphaned, "recovered, not orphaned");
        assert!(
            !s.lock_removed && !s.socket_removed,
            "nothing claimed as removed"
        );
        assert!(info.is_file(), "the new daemon's record stays");
        assert!(sock.exists(), "and so does its socket");
    }

    /// This user's 0.24.0-named task read back with the account's SID as
    /// principal runs for this user, as the bridge finds it: a warning about
    /// the name only, never a problem.
    #[test]
    fn the_old_name_with_this_accounts_sid_as_principal_is_this_users() {
        let old = crystalline_service::daemon_task::legacy_user_task_name("ada");
        let xml = format!(
            "<Task><Principals><Principal id=\"Author\"><UserId>{ADA_SID}</UserId></Principal></Principals></Task>"
        );
        let (task, repair) = assess_task(
            Some(old.as_str()),
            Some(xml.as_str()),
            r"WORK\ada",
            Some(ADA_SID),
            |_: &Path| true,
        );
        assert_eq!(task.finding, Some(TaskFinding::Ready(old.clone())));
        assert_eq!(repair, TaskRepair::Nothing);
        assert_eq!(
            task_finding(Some(old.as_str()), Some(xml.as_str()), r"WORK\ada", None),
            TaskFinding::ForOthers(old.clone()),
            "without this account's SID the principal is not known as ours"
        );
        let report = DoctorReport {
            daemon_task: Some(TaskDoctor {
                old_name: Some(old.clone()),
                ..task
            }),
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 0);
        let out = render_human(&report);
        assert!(out.contains(&format!("  ok ({old})\n")), "{out}");
        assert!(out.contains("[warning] the task"), "{out}");
        assert!(!out.contains("[problem]"), "{out}");
    }

    /// The 0.24.0 name is a warning, never a problem: the task still works.
    /// After `--fix` the move is said.
    #[test]
    fn a_task_with_the_old_name_is_a_warning_until_fix_moves_it() {
        let old = crystalline_service::daemon_task::legacy_user_task_name("ada");
        let new = crystalline_service::daemon_task::user_task_name("ada", ADA_SID);
        let mut report = DoctorReport {
            daemon_task: Some(TaskDoctor {
                finding: Some(TaskFinding::Ready(old.clone())),
                old_name: Some(old.clone()),
                ..TaskDoctor::default()
            }),
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 0);
        let out = render_human(&report);
        assert!(
            out.contains(&format!(
                "  [warning] the task {old} has the name from Crystalline 0.24.0. Run crystalline doctor --fix to give it a name with this account's SID\n"
            )),
            "{out}"
        );
        report.daemon_task = Some(TaskDoctor {
            finding: Some(TaskFinding::Ready(old.clone())),
            old_name: Some(old.clone()),
            registered_now: Some(new.clone()),
            moved_old: Some(old.clone()),
            ..TaskDoctor::default()
        });
        let out = render_human(&report);
        assert!(
            out.contains(&format!("  registered the task {new} for this user\n")),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "  removed the task {old}, which had the name from Crystalline 0.24.0\n"
            )),
            "{out}"
        );
        assert!(!out.contains("[warning] the task"), "{out}");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["daemon_task"]["moved_old"], serde_json::json!(old));
    }

    /// The own name carries the SID, so it is this user's however its
    /// account reads back; the 0.24.0 name is not, without a principal.
    #[test]
    fn only_the_name_with_this_accounts_sid_is_always_this_users() {
        let own = crystalline_service::daemon_task::user_task_name("ada", ADA_SID);
        let old = crystalline_service::daemon_task::legacy_user_task_name("ada");
        let mangled = "<Principal><UserId>WORK\\\u{fffd}\u{fffd}da</UserId></Principal>";
        assert_eq!(
            task_finding(
                Some(own.as_str()),
                Some(mangled),
                r"WORK\ada",
                Some(ADA_SID)
            ),
            TaskFinding::Ready(own.clone())
        );
        assert_eq!(
            task_finding(
                Some(old.as_str()),
                Some(mangled),
                r"WORK\ada",
                Some(ADA_SID)
            ),
            TaskFinding::ForOthers(old.clone()),
            "the old name carries no SID, so its account must match"
        );
    }

    #[test]
    fn a_task_that_does_not_run_for_this_user_is_a_problem_until_fix_registers_one() {
        let mut report = DoctorReport {
            daemon_task: Some(TaskDoctor {
                finding: Some(TaskFinding::Missing),
                ..TaskDoctor::default()
            }),
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 1);
        let out = render_human(&report);
        assert!(out.contains("daemon task:\n"), "{out}");
        assert!(out.contains("[problem] the task"), "{out}");
        assert!(out.contains("crystalline doctor --fix"), "{out}");

        report.daemon_task = Some(TaskDoctor {
            finding: Some(TaskFinding::Missing),
            gone_command: None,
            registered_now: Some(r"\Crystalline Daemon for ada".to_string()),
            error: None,
            ..TaskDoctor::default()
        });
        assert_eq!(report.remaining_problems(), 0);
        assert!(
            render_human(&report).contains(r"registered the task \Crystalline Daemon for ada"),
            "{}",
            render_human(&report)
        );

        report.daemon_task = Some(TaskDoctor {
            finding: Some(TaskFinding::Ready(r"\Crystalline\Daemon".to_string())),
            ..TaskDoctor::default()
        });
        assert_eq!(report.remaining_problems(), 0);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["daemon_task"]["finding"],
            serde_json::json!({ "state": "ready", "name": r"\Crystalline\Daemon" })
        );

        report.daemon_task = None;
        let json = serde_json::to_value(&report).unwrap();
        assert!(json.get("daemon_task").is_none(), "off Windows: {json}");
        assert_eq!(json["desktop_states"], serde_json::json!([]));
    }

    /// When the definition says nothing doctor can read about who the task
    /// runs for, doctor cannot tell, so it says nothing.
    #[test]
    fn a_task_whose_principal_cannot_be_read_is_not_reported_as_for_others() {
        let machine = crystalline_service::daemon_task::MACHINE_TASK_NAME;
        let ready = TaskFinding::Ready(machine.to_string());
        assert_eq!(task_finding(Some(machine), None, r"WORK\ada", None), ready);
        for garbled in [
            "\u{fffd}\u{fffd}\u{fffd}",
            "<Task><Principals></Principals></Task>",
            "<Principals><Principal id=\"Author\"><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>",
        ] {
            assert_eq!(
                task_finding(Some(machine), Some(garbled), r"WORK\ada", None),
                ready,
                "{garbled}"
            );
        }
    }

    /// The definition fixture this binary registers, starting `exe`.
    fn definition_starting(
        exe: &str,
        principal: &crystalline_service::daemon_task::TaskPrincipal,
    ) -> String {
        crystalline_service::daemon_task::task_xml(std::path::Path::new(exe), principal)
    }

    const GONE_EXE: &str = r"C:\Program Files\Crystalline & Co\bin\crystalline.exe";
    const OWN_TASK: &str =
        r"\Crystalline Daemon for ada (S-1-5-21-1004336348-1177238915-682003330-1001)";

    #[test]
    fn the_command_is_read_from_the_definition() {
        use crystalline_service::daemon_task::TaskPrincipal;
        let xml = definition_starting(GONE_EXE, &TaskPrincipal::AllUsers);
        assert_eq!(
            task_command(&xml).as_deref(),
            Some(std::path::Path::new(GONE_EXE)),
            "quotes and entities are taken off"
        );
        assert_eq!(task_command("<Principals></Principals>"), None);
    }

    /// Each task doctor may find, what it reports and what `--fix` may do.
    #[test]
    fn doctor_assesses_each_task_and_repairs_only_what_this_user_can() {
        use crystalline_service::daemon_task::{MACHINE_TASK_NAME, TaskPrincipal};
        let machine_xml = definition_starting(GONE_EXE, &TaskPrincipal::AllUsers);
        let own_xml = definition_starting(
            GONE_EXE,
            &TaskPrincipal::User {
                account: r"WORK\ada".to_string(),
            },
        );
        let bob = "<Principals><Principal><UserId>WORK\\bob</UserId></Principal></Principals><Command>C:\\x.exe</Command>";
        let here = |_: &Path| true;
        let gone = |_: &Path| false;

        let (task, repair) = assess_task(None, None, r"WORK\ada", None, gone);
        assert_eq!(task.finding, Some(TaskFinding::Missing));
        assert_eq!(repair, TaskRepair::Register, "nothing found");

        let (task, repair) = assess_task(
            Some(MACHINE_TASK_NAME),
            Some(&machine_xml),
            r"WORK\ada",
            None,
            here,
        );
        assert_eq!(
            task.finding,
            Some(TaskFinding::Ready(MACHINE_TASK_NAME.to_string()))
        );
        assert_eq!(task.gone_command, None);
        assert_eq!(repair, TaskRepair::Nothing);

        let (task, repair) = assess_task(
            Some(MACHINE_TASK_NAME),
            Some(&machine_xml),
            r"WORK\ada",
            None,
            gone,
        );
        assert_eq!(task.gone_command.as_deref(), Some(GONE_EXE));
        assert_eq!(
            repair,
            TaskRepair::Administrator,
            "a per-user task would never run: the bridge finds the machine task first"
        );

        let (task, repair) =
            assess_task(Some(MACHINE_TASK_NAME), Some(bob), r"WORK\ada", None, here);
        assert_eq!(
            task.finding,
            Some(TaskFinding::ForOthers(MACHINE_TASK_NAME.to_string()))
        );
        assert_eq!(repair, TaskRepair::Administrator);

        let (task, repair) = assess_task(
            Some(OWN_TASK),
            Some(&own_xml),
            r"WORK\ada",
            Some(ADA_SID),
            gone,
        );
        assert_eq!(task.finding, Some(TaskFinding::Ready(OWN_TASK.to_string())));
        assert_eq!(task.gone_command.as_deref(), Some(GONE_EXE));
        assert_eq!(
            repair,
            TaskRepair::Register,
            "this user's own task is replaced"
        );

        let (task, repair) = assess_task(Some(MACHINE_TASK_NAME), None, r"WORK\ada", None, gone);
        assert_eq!(
            (task.finding, task.gone_command, repair),
            (
                Some(TaskFinding::Ready(MACHINE_TASK_NAME.to_string())),
                None,
                TaskRepair::Nothing
            ),
            "no definition: doctor cannot tell"
        );
    }

    /// What each finding says, and whether it still counts after `--fix`.
    #[test]
    fn each_task_problem_names_the_task_and_what_to_do() {
        use crystalline_service::daemon_task::MACHINE_TASK_NAME;
        let text = |task: TaskDoctor| {
            let report = DoctorReport {
                daemon_task: Some(task),
                ..DoctorReport::default()
            };
            (render_human(&report), report.remaining_problems())
        };

        let (out, n) = text(TaskDoctor {
            finding: Some(TaskFinding::Ready(MACHINE_TASK_NAME.to_string())),
            gone_command: Some(GONE_EXE.to_string()),
            ..TaskDoctor::default()
        });
        assert!(
            out.contains(&format!(
                "  [problem] the task {MACHINE_TASK_NAME} starts {GONE_EXE}, which is gone. Repair or reinstall Crystalline with the MSI, or ask an administrator to remove the task.\n"
            )),
            "{out}"
        );
        assert_eq!(n, 1, "--fix registers nothing for it, so it stays");

        let (out, n) = text(TaskDoctor {
            finding: Some(TaskFinding::ForOthers(MACHINE_TASK_NAME.to_string())),
            ..TaskDoctor::default()
        });
        assert!(
            out.contains(&format!(
                "  [problem] the task {MACHINE_TASK_NAME} does not run for this user. Ask an administrator to repair or remove it.\n"
            )),
            "{out}"
        );
        assert!(!out.contains("doctor --fix"), "{out}");
        assert_eq!(n, 1);

        let (out, n) = text(TaskDoctor {
            finding: Some(TaskFinding::Ready(OWN_TASK.to_string())),
            gone_command: Some(GONE_EXE.to_string()),
            ..TaskDoctor::default()
        });
        assert!(
            out.contains(&format!(
                "[problem] the task {OWN_TASK} starts {GONE_EXE}, which is gone."
            )),
            "{out}"
        );
        assert!(out.contains("crystalline doctor --fix"), "{out}");
        assert!(!out.contains(MACHINE_TASK_NAME), "{out}");
        assert_eq!(n, 1);

        let (out, n) = text(TaskDoctor {
            finding: Some(TaskFinding::Ready(OWN_TASK.to_string())),
            gone_command: Some(GONE_EXE.to_string()),
            registered_now: Some(OWN_TASK.to_string()),
            error: None,
            ..TaskDoctor::default()
        });
        assert!(
            out.contains(&format!("registered the task {OWN_TASK} for this user")),
            "{out}"
        );
        assert_eq!(n, 0);

        let (out, _) = text(TaskDoctor {
            finding: Some(TaskFinding::Missing),
            ..TaskDoctor::default()
        });
        assert!(
            out.contains(&format!(
                "[problem] the task {MACHINE_TASK_NAME} is missing"
            )),
            "{out}"
        );
    }

    #[test]
    fn a_refused_task_query_is_a_problem_that_names_windows_words() {
        use crystalline_service::daemon_task::MACHINE_TASK_NAME;
        let report = DoctorReport {
            daemon_task: Some(TaskDoctor {
                finding: Some(TaskFinding::Refused(MACHINE_TASK_NAME.to_string())),
                refused: Some("ERROR: Access is denied.".to_string()),
                ..TaskDoctor::default()
            }),
            ..DoctorReport::default()
        };
        assert_eq!(report.remaining_problems(), 1);
        let out = render_human(&report);
        assert!(
            out.contains(&format!(
                "  [problem] Task Scheduler refused to say whether the task {MACHINE_TASK_NAME} exists (ERROR: Access is denied.), so doctor cannot tell whether Claude Desktop can start the daemon. Ask an administrator to check the task.\n"
            )),
            "{out}"
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["daemon_task"]["finding"],
            serde_json::json!({ "state": "refused", "name": MACHINE_TASK_NAME })
        );
        assert_eq!(json["daemon_task"]["refused"], "ERROR: Access is denied.");
    }

    /// A missing task may read as refused (the not-found words are the
    /// system's default language, `schtasks` speaks the user's), so `--fix`
    /// tries the repair it makes for a missing task.
    #[test]
    fn a_refused_task_query_is_repaired_like_a_missing_task() {
        use crystalline_service::daemon_task::{MACHINE_TASK_NAME, Refused};
        let (report, repair) = refused_task(Refused {
            task: MACHINE_TASK_NAME.to_string(),
            detail: "FEHLER: Das System kann die angegebene Datei nicht finden.".to_string(),
        });
        assert_eq!(
            report.finding,
            Some(TaskFinding::Refused(MACHINE_TASK_NAME.to_string()))
        );
        assert_eq!(
            report.refused.as_deref(),
            Some("FEHLER: Das System kann die angegebene Datei nicht finden.")
        );
        assert_eq!(task_fix(&report, repair), TaskFix::Register);
        let old = crystalline_service::daemon_task::legacy_user_task_name("ada");
        for repair in [
            TaskRepair::Nothing,
            TaskRepair::Register,
            TaskRepair::Administrator,
        ] {
            assert_eq!(
                task_fix(
                    &TaskDoctor {
                        old_name: Some(old.clone()),
                        ..report.clone()
                    },
                    repair
                ),
                TaskFix::Register,
                "a refused finding always tries the register, an old name or not ({repair:?})"
            );
        }
    }

    #[test]
    fn a_fix_after_a_refused_query_still_shows_windows_words() {
        use crystalline_service::daemon_task::MACHINE_TASK_NAME;
        const OWN_TASK: &str = r"\Crystalline Daemon for ada (S-1-5-21-1-2-3-1001)";
        let refused = || TaskDoctor {
            finding: Some(TaskFinding::Refused(MACHINE_TASK_NAME.to_string())),
            refused: Some("ERROR: Access is denied.".to_string()),
            ..TaskDoctor::default()
        };
        let report = |task: TaskDoctor| DoctorReport {
            daemon_task: Some(task),
            ..DoctorReport::default()
        };

        let registered = report(TaskDoctor {
            registered_now: Some(OWN_TASK.to_string()),
            ..refused()
        });
        let out = render_human(&registered);
        assert!(
            out.contains(&format!("registered the task {OWN_TASK} for this user")),
            "{out}"
        );
        assert!(out.contains("(ERROR: Access is denied.)"), "{out}");
        assert_eq!(registered.remaining_problems(), 0);

        let failed = report(TaskDoctor {
            error: Some("ERROR: Access is denied to register.".to_string()),
            ..refused()
        });
        let out = render_human(&failed);
        assert!(
            out.contains(&format!(
                "  [problem] Task Scheduler refused to say whether the task {MACHINE_TASK_NAME} exists (ERROR: Access is denied.)"
            )),
            "{out}"
        );
        assert!(
            out.contains("--fix could not register it: ERROR: Access is denied to register."),
            "{out}"
        );
        assert_eq!(failed.remaining_problems(), 1);
    }

    /// A harness without a session hook has no hook file: `harness_paths`
    /// names its config folder, and doctor must not read that as a file.
    #[test]
    fn a_dialect_without_a_hook_file_reads_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            check_profile_hook(&crystalline_core::HookDialect::None, tmp.path()),
            Ok(false)
        );
        assert!(check_profile_hook(&HarnessKind::Gemini.profile().hooks, tmp.path()).is_err());
    }
}

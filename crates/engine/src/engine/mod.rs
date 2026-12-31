//! The shared service engine.
//!
//! Every data operation (the MCP tools, the CLI data commands and the ctl
//! sync and reindex) runs through one [`Engine`]. It owns a single boxed
//! [`Store`] (`dyn Store`) behind a [`StoreLock`] so the backend's
//! single-connection model is honoured across the daemon's many tasks, the
//! optional embedding provider (built once), the resolved config and the chunk
//! parameters. The concrete backend is chosen at open time by the store factory
//! from the `database` config block.
//!
//! Files are the source of truth: every mutation writes the file first, then
//! upserts that single file into the store using the on-disk file stamp, so the
//! daemon's debounced watcher classifies the file as unchanged and never
//! reprocesses it (the idempotency guard, see `research/single-instance-ipc.md`).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crystalline_core::attachment::suffixed_asset_path;
use crystalline_core::config::registration::{
    Registration, RegistrationRequest, case_twin, case_twin_refusal, choose_domain_name,
    decide_registration, infer_name_origin, needs_manifest_write_back, validate_domain_name,
};
use crystalline_core::config::{
    DomainEntry, DomainKind as CoreDomainKind, GlobalConfig, NameOrigin, OriginConfig, Provision,
    ResponseFormat, ShareIdentityMode, VerifyConfig,
};
use crystalline_core::emit::{
    SectionOp, append_body, apply_section_op, prepend_body, remove_frontmatter_field,
    set_evolve_ack, set_frontmatter_field, set_frontmatter_number, set_stale_after, set_verified,
    touch_generated,
};
use crystalline_core::relink::Relink;
use crystalline_core::schema::{self, Schema};
use crystalline_core::time::{self, Day, OffsetStamp, Stamp};
use crystalline_core::{
    CrystallineUrl, DomainLayout, EVOLVE_ACK_KEY, Engram, EvolveAck, Frontmatter, HarnessKind,
    LinkForm, LinkTarget, Manifest, PathClass, ReflectionMode, YamlValue, domain_name_at,
    domain_name_of_source, is_lower_hyphen, parse_engram, parse_engram_lossless, slash_rel,
    slugify,
};
use crystalline_index::ReadStore;
use crystalline_index::reader::LockedReader;
use crystalline_index::{
    AckCounts, AckEntry, AttachmentRow, ChunkParams, Class, DEFAULT_RETIRED_WEIGHT,
    DEFAULT_SALIENCE_WEIGHT, DomainHost, DomainId, DomainKind, DomainLookup, DomainStats,
    EMBED_PAGE_SIZE, EdgeKind, EmbeddingProvider, EngramDescriptor, EngramFacts, EngramId,
    EngramRecord, EngramSummary, FactObservation, Family, FileStamp, Finding, GraphNode,
    GraphSlice, HostClaim, InboundQuery, IndexError, PathChange, RULES, RebuildKind, RecentFilter,
    ReindexHooks, SearchMode, SearchOrder, SearchQuery, ShareFacts, Store, StoreLock, StoredEngram,
    SweepInput, SweepOptions, SweepReport, SyncReport, apply_scan, chunk_engram,
    configured_model_id, detect, is_retired_status, lookup_in_domain, order_jobs_for_batching,
    parse_metadata_filters, provider_from_config, rank, reindex_domains, resolve_forward_refs,
    retired_factor, rule_info, salience_prior, scan_domain, scan_paths,
};
use crystalline_remote::changes::{LocalChange, LocalChanges};
use crystalline_remote::ops::{self, DiscardTarget};
use crystalline_remote::{
    GitHubProvider, OriginSpec, Provider, RemoteError, StoredToken, TokenIdentity, TokenStore,
};
use indexmap::IndexMap;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::changes::{
    Change, ChangeKind, DomainAudience, DomainChanged, EngramChanged, MovedFrom,
    ReflectionChangeKind, change_label,
};
use crate::collab::session::AgentPeer;
use crate::config_read::{ConfigFile, ConfigReadError, ConfigReader};
use crate::domain_view::{DomainView, ShadowedFacts, shown};
use crate::failure_watch::FailureWatch;
use crate::measured_provider::MeasuredProvider;
use crate::origin;
use crate::overlay::{self, EnvOverlay, LoadedConfig};
use crate::params::*;
use crate::poller;
use crate::review::{self, ActorDrafts, FoldChoice, ReviewModeConfirm};
use crate::settings;
use crate::share_staging::{self, PreparedShare};
use crate::similar::{
    self, SIMILAR_BACKLOG_POLL, SIMILAR_BACKLOG_WAIT, SIMILAR_LIMIT, SIMILAR_PAGE, SIMILAR_TIMEOUT,
    SimilarEngram, SimilarProbe,
};

/// Build the future `make` returns in this function's own frame and box it.
///
/// For a large inner await on a deep path: `boxed(|| self.inner(..)).await`.
/// In a debug build an `async fn`'s poll frame keeps a slot as large as each
/// future it builds, and its state embeds them, so every caller above grows
/// with the whole call tree below. Built here, the future's bytes sit on this
/// frame only while it is made, and the caller holds a pointer. The deepest
/// tests run on a 2 MiB thread, where those kilobytes add up.
pub(crate) fn boxed<'a, F>(make: impl FnOnce() -> F) -> futures::future::BoxFuture<'a, F::Output>
where
    F: std::future::Future + Send + 'a,
{
    Box::pin(make())
}

/// How many seed ids one [`ReadStore::neighbors`] call takes during a consolidation
/// sweep. The backends inline the seed list into an SQL `IN (...)`, so a whole
/// domain in one call would build a statement proportional to its size. The
/// slices are merged afterwards, which is what keeps the resolved degrees
/// whole-index correct rather than per-chunk.
const NEIGHBOR_CHUNK: usize = 5_000;

/// The most nodes one [`Engine::graph_neighborhood`] response carries. A graph
/// view is read by eye, and past a couple of hundred nodes it is a hairball
/// rather than a picture; the ceiling also keeps a hand-written `max_nodes` from
/// asking for a whole index in one payload. A cut slice says so through its
/// `truncated` flag rather than pretending to be whole.
const MAX_GRAPH_NODES: usize = 150;

/// The most engrams one level of [`Engine::browse_domain`] carries.
///
/// The tree is a navigation aid, not the listing: a sidebar exists to get a
/// reader into a folder, and the folder listing - paged, filterable, and
/// server-side - is what shows a folder holding thousands of engrams. A level
/// past this cap is cut rather than loaded, and says so through `truncated`
/// beside the `total` the level really holds, so a client can send its reader
/// to the listing instead of drawing a tree nobody can read.
///
/// The number is generous on purpose: a folder anyone still navigates by tree
/// is well under it, so in practice the cap is the ceiling that keeps one
/// window-focus refetch from loading a whole domain, not a limit a real folder
/// runs into.
pub const TREE_LEVEL_CAP: usize = 500;

/// The largest page a search or a listing hands back.
///
/// The page size is client-controlled and the filter-only path projects whole
/// bodies through a sorter that turso bounds by exactly this number, so an
/// unclamped `limit` lets any reader ask the database to hold a hundred
/// thousand engram bodies at once (the 2026-08-11 query-spill audit, whose
/// sharpest finding this closes: the bound on that sorter must not be the
/// caller's to choose). A hundred rows is more than a page anyone reads and far
/// less than a page anyone can weaponize; a client that wants more pages
/// through them, which is what the envelope's `total` is for.
///
/// Clamped rather than refused, like every other bound on this surface: a hand
/// written URL asking for too much gets the largest page there is, not a 4xx.
///
/// The same number as `MAX_INBOUND_LIMIT` and for the same reason, kept as
/// its own constant because the two bound different queries and either could
/// move without the other: this one bounds a sorter holding bodies, that one
/// bounds how much of the reference index a popover materializes.
pub const MAX_PAGE_LIMIT: usize = 100;

/// The deepest level [`Engine::browse_domain`] walks.
///
/// The depth cut is pushed into SQL as a pattern that grows one term per level,
/// and `depth` arrives from a request, so this is where an absurd number stops
/// before it builds an absurd pattern. No domain nests folders anywhere near
/// this deep, which is what makes the clamp invisible to a real tree.
const TREE_MAX_DEPTH: usize = 64;

/// The default `evolve_engrams` page size. Small on purpose: the queue is meant
/// to be worked top-down and agreed item by item, not read in bulk. Public so
/// a merged page over connected servers is cut at the same size.
pub const EVOLVE_DEFAULT_LIMIT: usize = 10;

/// The default `search_engrams` page size. Public so a merged page over
/// connected servers is cut at the same size.
pub const SEARCH_DEFAULT_LIMIT: usize = 10;

/// The largest `evolve_engrams` page size.
pub const EVOLVE_MAX_LIMIT: usize = 100;

/// The largest `inbound_references` page size.
///
/// A ceiling rather than a suggestion, because the bound on how much of an
/// index one request may materialize must not be the caller's to choose: an
/// engram a few thousand engrams point at is exactly the case this endpoint
/// exists for, and `?limit=<enormous>` would turn the endpoint that makes that
/// engram cheap into the one way to load all of it at once. A hundred is well
/// past any popover page and small enough that the widest answer is still one
/// screenful of rows.
const MAX_INBOUND_LIMIT: usize = 100;

/// The fixed instruction every `evolve_engrams` response carries. It states the
/// authority the queue does and does not have, so an agent working it never
/// treats detection as permission to rewrite the archive.
pub const EVOLVE_GUIDANCE: &str = "This queue changes nothing by itself. Present it and agree what to work before any write. \
     Items marked mechanical complete intent the archive already records - fix those directly and summarize once. \
     Items marked judgment change what the archive claims - read the engram, propose and wait for a yes, one at a time. \
     A lifecycle finding never knows whether a change is a correction or a replacement; read and decide with the edit-versus-supersede test. \
     Act only on the evidence stated: this sweep detects by dates, links, graph shape, embedding similarity and stored model scores; similarity is not a contradiction, and a V302 row is a possible contradiction a local model read, a question and never proof that two engrams disagree. \
     Re-run the same scope when done.";

/// The frontmatter keys `edit_engram`'s `set_frontmatter` operation may write:
/// the lifecycle surface an agent tends while keeping knowledge honest, plus
/// one engram's `tags`. `resource` and `source_version` are the source a piece
/// of knowledge was taken from and the version of it that was read; a
/// re-ingest moves both. `sources` lists every location the engram was
/// distilled from, which a `$contains` filter finds it by, so an ingesting
/// agent keeps it current as locations change. Every other key is refused
/// there, because identity (`permalink`, `title`, `type`), the record of when
/// knowledge was captured (`recorded_at`) and the write provenance
/// (`generated`) are owned by the tools that maintain them and a blind
/// assignment would corrupt an address or a history. Bulk tag hygiene across a
/// domain stays with `crystalline tags`.
pub const SETTABLE_FRONTMATTER_KEYS: &[&str] = &[
    "tags",
    "status",
    "valid_from",
    "valid_to",
    "stale_after",
    "source_date",
    "resource",
    "source_version",
    "sources",
    "salience",
    "verified",
    "evolve_ack",
];

/// The keys `set_frontmatter` writes on a skill engram (`type: skill`) only,
/// beside [`SETTABLE_FRONTMATTER_KEYS`]: a new `name` renames the skill and
/// moves its files, and `version` meets the version rules every skill write
/// meets. On any other engram both are refused.
pub const SKILL_SETTABLE_KEYS: &[&str] = &["name", "version"];

/// The settable keys whose value is a list: `set_frontmatter` takes the whole
/// new list as `values` and writes it as a block list, where every other key
/// takes one `value`. `tags` folds each entry to the tag spelling; `sources`
/// keeps each entry exactly as given.
pub const LIST_FRONTMATTER_KEYS: &[&str] = &["tags", "sources"];

/// [`SETTABLE_FRONTMATTER_KEYS`] rendered for an error message.
fn settable_keys() -> String {
    SETTABLE_FRONTMATTER_KEYS.join(", ")
}

/// The OKF actor recorded as `generated.by` when nothing else identifies the
/// writer: no `identity.actor` setting and no client identity from the MCP
/// handshake. Follows the spec's agent form, `name/version`.
pub const DEFAULT_ACTOR: &str = "crystalline/mcp";

/// The OKF actor a CLI-driven write records when `identity.actor` is unset.
/// The CLI is an automated job from the knowledge's point of view, so it takes
/// the spec's `process:name` form.
pub const CLI_ACTOR: &str = "process:crystalline-cli";

/// The ceiling [`sanitize_actor`] keeps an actor token to, in kept characters.
/// Exposed with it, because a caller composing an actor out of two halves has
/// to budget against the same number to know what will survive the pass.
#[doc(hidden)]
pub const ACTOR_MAX_CHARS: usize = 120;

/// Normalize a client-supplied identity into an OKF actor token: whitespace
/// runs collapse to a single hyphen, control characters and the flow-mapping
/// punctuation that would need quoting are dropped and the result is capped, so
/// a client that calls itself "Some Client (beta)" still yields a clean
/// `generated.by`.
///
/// Doc-hidden and `pub` rather than `pub(crate)`, because an actor composed
/// out of two halves has to sanitize each half on its own rather than the
/// composition (the service crate's `mcp::compose_actor`): a single pass over
/// the joined string lets the client-supplied half spend the whole budget and
/// truncate away the half the server asserts.
#[doc(hidden)]
pub fn sanitize_actor(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut kept = 0usize;
    let mut pending_gap = false;
    for c in raw.trim().chars() {
        if kept >= ACTOR_MAX_CHARS {
            break;
        }
        if c.is_whitespace() {
            pending_gap = !out.is_empty();
            continue;
        }
        if c.is_control() || matches!(c, '{' | '}' | '[' | ']' | ',' | '"' | '\'' | '\\') {
            continue;
        }
        if pending_gap {
            out.push('-');
            kept += 1;
            pending_gap = false;
        }
        out.push(c);
        kept += 1;
    }
    out.trim_matches('-').to_string()
}

/// The model a write records beside the actor it is recording, or `None` when
/// none was reported and whenever the actor is a person.
///
/// **A `human:` actor never carries a model.** The prefix is what OKF's trust
/// tier and the evolve sweep read as "a person wrote this", so a model reported
/// beside it would say a model produced words a person typed. Every other actor
/// takes the model as reported, a client-composed one and a configured agent
/// identity like `team-bot/1.0` alike.
///
/// **The drop lives here rather than at the surface that takes the parameter**,
/// because this is the first place the actor is actually known: `identity.actor`
/// can pin a `human:` form that no caller can see ([`Engine::actor`]). The
/// value is sanitized with [`sanitize_actor`] on the way through, so a reported
/// id can no more break the flow mapping it is written into than an actor can,
/// and an id that sanitizes away is absence.
///
/// The prefix is matched the way the sweep matches it: case-insensitively, over
/// a byte slice taken with `get` so an actor whose sixth byte lands inside a
/// multi-byte character simply does not match.
pub(crate) fn stamped_model(actor: &str, model: Option<&str>) -> Option<String> {
    if actor
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("human:"))
    {
        return None;
    }
    model.map(sanitize_actor).filter(|m| !m.is_empty())
}

/// The default host-lock heartbeat interval, seconds. Overridable via
/// `CRYSTALLINE_HEARTBEAT_SECS` (used to drive fast multi-instance verification).
const DEFAULT_HEARTBEAT_SECS: i64 = 30;

/// The probability of following an edge rather than teleporting back to a
/// seed during context ranking; the standard PageRank damping factor.
const CONTEXT_DAMPING: f64 = 0.85;
/// Power-iteration cap for context ranking. Context slices are tens of
/// nodes, far past convergence at this count.
const CONTEXT_MAX_ITERATIONS: usize = 50;
/// Early-exit threshold on the L1 delta between iterations. Data-dependent
/// only, so ranking stays deterministic.
const CONTEXT_TOLERANCE: f64 = 1e-10;

/// Read a positive-integer seconds value from an environment variable, falling
/// back to `default` when unset, empty, unparseable or non-positive, and held
/// at [`crystalline_index::MAX_ENV_SECS`] above it, so no instant computed
/// from it leaves the range a date can hold.
fn env_secs(key: &str, default: i64) -> i64 {
    env_secs_from(std::env::var(key).ok().as_deref(), default)
}

/// [`env_secs`] for the variable's value `raw`.
fn env_secs_from(raw: Option<&str>, default: i64) -> i64 {
    raw.and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .map_or(default, |n| n.min(crystalline_index::MAX_ENV_SECS))
}

/// An error from an engine operation, mapped to actionable tool errors.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// A referenced domain is not registered. The one variant for every
    /// unknown name: another one would tell a hidden domain from a name
    /// nobody registered. The engine builds it with
    /// `Engine::unknown_domain_error` only.
    #[error("{}", unknown_domain_text(.domain, .registered, .config.as_ref()))]
    UnknownDomain {
        /// The requested domain.
        domain: String,
        /// The registered domain names.
        registered: Vec<String>,
        /// What the config file says to it, for the machine owner only.
        config: Option<ConfigNote>,
    },
    /// The engram or section was not found.
    #[error("{0}")]
    NotFound(String),
    /// A bare identifier matched engrams in more than one domain.
    #[error("{0}")]
    Ambiguous(String),
    /// A write would clobber an existing engram without `overwrite`.
    #[error("{0}")]
    Conflict(String),
    /// The request was malformed.
    #[error("{0}")]
    Invalid(String),
    /// A configuration write was refused because the file cannot be read. It
    /// is classed as an [`EngineError::Invalid`] everywhere. The path and the
    /// reason are there for the machine owner only.
    #[error("{}", configure::config_unreadable_text(.0.as_ref()))]
    ConfigUnreadable(Option<ConfigReadError>),
    /// A content mutation was attempted against a read-only instance.
    #[error("this instance is read-only; content mutations are disabled")]
    ReadOnly,
    /// A write into a domain whose MANIFEST says `read_only: on`. Carries
    /// [`read_only_sentence`] for that domain, which names the one way back;
    /// every surface speaks it unchanged except MCP's refusal of a switch-off
    /// (`mcp_unlock_refusal` in the service crate). Raised only about a
    /// domain the caller may see ([`Engine::refuse_read_only_domain`] screens
    /// first), so it discloses nothing by existing.
    #[error("{0}")]
    DomainReadOnly(String),
    /// The caller is known, may see the thing they addressed, and is not
    /// allowed to do this to it. Distinct from [`EngineError::UnknownDomain`],
    /// which is what a caller who may not see it gets: this variant is only
    /// ever raised about something the caller can already see, so it discloses
    /// nothing by existing. The message names who *can*, because "forbidden"
    /// on a domain somebody reads every day is otherwise indistinguishable
    /// from a bug.
    #[error("{0}")]
    Forbidden(String),
    /// The request would destroy knowledge that only exists here, and it did
    /// not say so. Not a permission problem and not a malformed request: the
    /// caller may do this and asked for it correctly, and the server is
    /// refusing to guess that the loss was intended. The message names the flag
    /// that says it was, on every surface that has one.
    #[error("{0}")]
    ConfirmationRequired(String),
    /// An interactive connect action (`connect_with_token`,
    /// `start_device_connect`) was attempted while `CRYSTALLINE_GITHUB_TOKEN`
    /// is set. This machine's identity is fixed by the environment, so there
    /// is nothing for a sign-in to change until the variable is unset.
    #[error(
        "this machine's GitHub identity comes from CRYSTALLINE_GITHUB_TOKEN; unset it to sign in interactively"
    )]
    EnvTokenConnect,
    /// A device-flow sign-in was started while another identity's was still in
    /// flight. There is exactly one flow slot per engine and it is tagged with
    /// the credential it will store into (see `Engine::begin_device_flow`), so
    /// two sign-ins cannot complete into each other's slot; the second caller
    /// is told to wait rather than silently joining somebody else's flow.
    #[error(
        "another sign-in is in progress on this instance: wait for it to finish, then start yours again"
    )]
    ConnectInProgress,
    /// A filesystem error.
    #[error("io error at {path}: {source}{}", crystalline_core::config::io_hint_suffix(.path, .source))]
    Io {
        /// The path involved.
        path: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The caller asked for something this domain's own shape cannot honor as
    /// asked, and the message names the way in. Not a permission problem: the
    /// caller may well be allowed, and on a domain that takes changes directly
    /// the very same call would land. Distinct from [`EngineError::Invalid`]
    /// too, which is a malformed request - this one is well formed and simply
    /// arrived without something the domain requires, so the message is
    /// teaching text rather than a complaint.
    #[error("{0}")]
    Refused(String),
    /// An error from the storage or parse layer.
    #[error("{0}")]
    Internal(String),
    /// The database had no connection ready in time: it was busy, or it did
    /// not answer. The request did nothing,
    /// so the caller may try again; the message says so in plain words and
    /// reaches the person (REST answers it with 503).
    #[error("{0}")]
    Busy(String),
    /// A configuration document save whose commit went out and whose outcome
    /// is unknown: the document may or may not be stored. The caller reads the
    /// document again instead of assuming either outcome.
    #[error("{0}")]
    ConfigMaybeStored(String),
    /// A GitHub collaboration error from the remote origin engine, surfaced
    /// with its message verbatim: every `RemoteError` variant is already
    /// actionable product copy (see `crystalline_remote::error`), so this
    /// never re-wraps or restates it. Deliberately not `#[from]`: thiserror
    /// would then also derive `source()` pointing back at the same
    /// `RemoteError`, and since its text is identical to this variant's own
    /// `Display`, a top-level `anyhow` printer would show the message twice
    /// (once as the error, once as its "caused by"). The manual `From` impl
    /// below converts without that, mirroring `IndexError`'s and
    /// `SettingsError`'s conversions in this file.
    #[error("{0}")]
    Remote(crystalline_remote::RemoteError),
}

/// What an [`EngineError::UnknownDomain`] tells the machine owner about the
/// config file the engine looked the name up in. It names a path of this
/// machine, so nobody else gets one ([`crate::owner_call`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigNote {
    /// The file was read and does not hold the name.
    Read(PathBuf),
    /// There is no file at this path.
    Missing(PathBuf),
    /// The file cannot be read, so whether it holds the name is not known.
    Unreadable(ConfigReadError),
}

/// The text of an [`EngineError::UnknownDomain`].
fn unknown_domain_text(domain: &str, registered: &[String], config: Option<&ConfigNote>) -> String {
    let names = registered.join(", ");
    let unknown = format!("domain '{domain}' not registered; registered: [{names}]");
    match config {
        None => unknown,
        Some(ConfigNote::Read(path)) => format!("{unknown}; config file: {}", path.display()),
        Some(ConfigNote::Missing(path)) => {
            format!(
                "{unknown}; config file: {} (does not exist)",
                path.display()
            )
        }
        Some(ConfigNote::Unreadable(error)) => {
            format!("domain '{domain}' cannot be looked up: {error}; known domains: [{names}]")
        }
    }
}

impl EngineError {
    /// The text of this error for a place where it is kept and somebody else
    /// reads it later (the last result of a pull, of a restore): without what
    /// only the machine owner is told.
    pub(crate) fn text_to_keep(&self) -> String {
        match self {
            EngineError::UnknownDomain {
                domain, registered, ..
            } => unknown_domain_text(domain, registered, None),
            EngineError::ConfigUnreadable(_) => configure::config_unreadable_text(None),
            other => other.to_string(),
        }
    }
}

impl From<crystalline_remote::RemoteError> for EngineError {
    fn from(e: crystalline_remote::RemoteError) -> Self {
        EngineError::Remote(e)
    }
}

/// The one sentence a refused compare-and-swap speaks, wherever the comparison
/// happened. It opens with the store's own `stale edit` wording (see
/// `IndexError::StaleEdit`) because that phrase is the seam: the database
/// enforces the swap for virtual domains and [`Engine::save_engram`] enforces
/// it by hand for file domains, and the HTTP layer classifies both as the same
/// conflict by looking for it. Keep the prefix stable.
fn stale_edit_message(expected: &str, found: &str) -> String {
    format!(
        "stale edit: engram changed since it was read \
         (expected {expected}, found {found}); re-read and retry"
    )
}

/// The gate a whole-document write goes through before anything is written: a
/// document that is not an engram would poison the index on reindex.
///
/// This is the one hard gate, and it is deliberately narrow: the text must
/// parse (clean UTF-8, frontmatter that is a YAML mapping) and must carry
/// frontmatter that actually says something, because a save that drops it
/// silently strips the engram's type, title, permalink, tags and status at
/// once, leaving the index to fall back to the path slug. An empty block is
/// that same strip wearing delimiters, so it is refused the same way.
/// Everything a document can get wrong while still being an engram - a missing
/// tag, a permalink that is not a slug, an inverted validity window - is the
/// validation endpoint's business to report, not this path's to refuse: an
/// engram that already carries such a flaw must stay editable, since fixing it
/// here is what the editor is for.
///
/// One function for the save and the restore, which have always refused the
/// same shapes in the same words; a co-editing room's saver reaches it through
/// the save it calls.
fn refuse_not_an_engram(content: &str) -> Result<()> {
    let parsed = parse_engram_lossless(content).map_err(|e| EngineError::Invalid(e.to_string()))?;
    if !parsed.has_frontmatter || parsed.raw_frontmatter.trim().is_empty() {
        return Err(EngineError::Invalid(
            "the document carries no frontmatter, so it is not an engram; \
             keep the --- delimited frontmatter block, and the type, title, \
             permalink and tags in it, at the top of the file"
                .into(),
        ));
    }
    Ok(())
}

/// The word one detected change is reported by, everywhere this feature
/// names a kind.
fn change_kind(change: &LocalChange) -> &'static str {
    match change {
        LocalChange::Added { .. } => "added",
        LocalChange::Modified { .. } => "modified",
        LocalChange::Deleted { .. } => "deleted",
    }
}

/// The targets a team discard actually runs, with every digest the caller left
/// out filled in from the change the list shows now.
///
/// `discard_local_files` guards each target against the digest the caller
/// looked at, so an addition or a modification with no digest would refuse as
/// `changed_since` and never be discardable at all. A caller that names no
/// digest is not skipping the guard by accident: it is saying "discard what
/// the list shows", which is what an agent calling without `expected` means.
/// So the digest is read off the detected change itself. A deletion keeps
/// `None`, which is the absence its own guard checks for, and a path that
/// resolves to no change is passed through untouched so the loop refuses it in
/// its own words.
fn fill_unguarded(targets: &[DiscardTarget], local: &LocalChanges) -> Vec<DiscardTarget> {
    targets
        .iter()
        .map(|target| {
            if target.sha256.is_some() {
                return target.clone();
            }
            let filled = match ops::resolve_local_change(local, &target.path) {
                Some(LocalChange::Added { sha256, .. })
                | Some(LocalChange::Modified { sha256, .. }) => Some(sha256.clone()),
                _ => None,
            };
            DiscardTarget {
                path: target.path.clone(),
                sha256: filled,
            }
        })
        .collect()
}

/// What one offline read of a team domain's unshared delta needs: the domain
/// root, its origin state directory, the base every comparison is made
/// against, with the source of every stamp (`ops::unshared_sources`), and the
/// delta detection found against its stamps. What
/// [`Engine::team_local_changes`] hands its callers.
type TeamChanges = (PathBuf, PathBuf, ops::TipSources, LocalChanges);

/// Renders one side of a conflict for [`Engine::origin_conflict_detail`]: an
/// absent side is `null`, a UTF-8 one is a JSON string, and a side that
/// exists but is not UTF-8 is `null` with `note` set to say which side was
/// omitted and why. A later non-UTF-8 side overwrites an earlier note, so the
/// note names whichever side was last found unreadable; a caller reading it
/// learns that at least one side is binary, and the null tells it which.
fn utf8_side(bytes: Option<Vec<u8>>, name: &str, note: &mut Option<String>) -> Value {
    match bytes {
        None => Value::Null,
        Some(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Value::String(text),
            Err(_) => {
                *note = Some(format!("the {name} side is not UTF-8 and is omitted"));
                Value::Null
            }
        },
    }
}

#[cfg(test)]
mod utf8_side_tests {
    use super::*;

    #[test]
    fn an_absent_side_is_null_without_a_note() {
        let mut note = None;
        assert_eq!(utf8_side(None, "local", &mut note), Value::Null);
        assert!(note.is_none());
    }

    #[test]
    fn a_utf8_side_is_the_text_itself() {
        let mut note = None;
        let v = utf8_side(Some(b"line one\n".to_vec()), "base", &mut note);
        assert_eq!(v, Value::String("line one\n".to_string()));
        assert!(note.is_none());
    }

    #[test]
    fn a_non_utf8_side_is_null_and_names_itself_in_the_note() {
        let mut note = None;
        // A lone 0x80 continuation byte is never valid UTF-8.
        let v = utf8_side(Some(vec![0x80, 0x00, 0xff]), "upstream", &mut note);
        assert_eq!(v, Value::Null);
        let note = note.expect("a binary side sets the note");
        assert!(note.contains("upstream"), "{note}");
        assert!(note.contains("not UTF-8"), "{note}");
    }
}

impl From<crystalline_index::IndexError> for EngineError {
    fn from(e: crystalline_index::IndexError) -> Self {
        match e {
            crystalline_index::IndexError::Constraint(m) => EngineError::Conflict(m),
            crystalline_index::IndexError::NotFound(m) => EngineError::NotFound(m),
            crystalline_index::IndexError::Invalid(m) => EngineError::Invalid(m),
            crystalline_index::IndexError::NotHost(m)
            | crystalline_index::IndexError::HostMoveChanged(m) => EngineError::Conflict(m),
            crystalline_index::IndexError::InDomain { source, .. }
                if matches!(
                    *source,
                    crystalline_index::IndexError::NotHost(_)
                        | crystalline_index::IndexError::HostMoveChanged(_)
                ) =>
            {
                EngineError::Conflict(source.to_string())
            }
            // A stale compare-and-swap surfaces as a conflict, mirroring the
            // expected_replacements ergonomics: re-read and retry.
            crystalline_index::IndexError::StaleEdit { expected, found } => {
                EngineError::Conflict(stale_edit_message(&expected, &found))
            }
            busy @ (crystalline_index::IndexError::Busy { .. }
            | crystalline_index::IndexError::Unreachable { .. }) => {
                EngineError::Busy(busy.to_string())
            }
            other => EngineError::Internal(other.to_string()),
        }
    }
}

#[cfg(all(test, unix))]
mod temp_write_tests {
    use super::*;

    /// A write that cannot make its temporary file names the file the caller
    /// asked for, in the same words at every try.
    #[test]
    fn a_failed_write_names_the_file_and_not_its_temporary_one() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("eng");
        std::fs::create_dir(&dir).unwrap();
        let page = dir.join("alpha.md");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let modified = std::time::SystemTime::now();
        let errors = [
            write_file(&page, "a").unwrap_err().to_string(),
            write_file(&page, "a").unwrap_err().to_string(),
            write_file_keeping_modified(&page, "a", modified)
                .unwrap_err()
                .to_string(),
        ];
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        for error in errors {
            assert_eq!(
                error,
                format!(
                    "io error at {}: Permission denied (os error 13)",
                    page.display()
                )
            );
        }
    }
}

// The whole module is macos-gated, not just the test: on other platforms a
// gated-out lone test would leave `use super::*` dangling and fail clippy.
#[cfg(all(test, target_os = "macos"))]
mod error_tests {
    use super::*;

    #[test]
    fn io_display_carries_the_privacy_hint_for_eperm_under_documents() {
        let path = crystalline_core::config::expand_tilde("~/Documents/x")
            .to_string_lossy()
            .to_string();
        let e = EngineError::Io {
            path,
            source: std::io::Error::from_raw_os_error(1),
        };
        assert!(e.to_string().contains("Files and Folders"), "{e}");
    }
}

/// The result type used across the engine.
pub type Result<T> = std::result::Result<T, EngineError>;

/// One engram's exact file text and identity, as [`Engine::engram_text`]
/// returns it. The `checksum` is the same CAS token a save takes back.
#[derive(Debug, Clone)]
pub struct EngramText {
    /// The owning domain name.
    pub domain: String,
    /// The engram permalink.
    pub permalink: String,
    /// The domain-relative file path, forward-slashed, with the `.md` suffix.
    pub path: String,
    /// The engram's full markdown, byte for byte as stored.
    pub content: String,
    /// The content checksum: the CAS token of the next save.
    pub checksum: String,
}

/// A domain's MANIFEST source as the editor reads it: the markdown, or the
/// fact that the domain has none yet.
///
/// `missing` rather than an error, because a domain without a MANIFEST is
/// the one an admin opens the editor to fix. A missing MANIFEST reads as the
/// empty text, so its save token is the checksum of nothing and a save
/// carrying that token creates it ([`Engine::save_manifest`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestSource {
    /// The markdown as stored, frontmatter included; empty when `missing`.
    pub markdown: String,
    /// True when the domain has no MANIFEST yet.
    pub missing: bool,
}

/// A stage-boundary progress callback for a long connect:
/// (step, total steps, message). Sync and cheap by contract; the MCP
/// layer bridges it onto async notifications through a channel.
pub type OriginProgress = std::sync::Arc<dyn Fn(u64, u64, &str) + Send + Sync>;

// --- connect auth (a testable seam over crystalline_remote::github::auth) ---

/// The GitHub identity calls the `configure` tool's connect actions need:
/// validating a token and running a device flow to completion. Production
/// always uses `RealConnectAuth`, a thin pass-through to
/// `crystalline_remote::github::auth`; tests inject a fake so the
/// pending-connect state machine (one flow at a time, a landed outcome
/// reported once, the slot cleared after) can be driven deterministically,
/// with no real device flow, network access or OS keychain interaction.
#[async_trait::async_trait]
pub trait ConnectAuth: Send + Sync {
    /// Starts a device-flow sign-in, returning the code to show the user.
    async fn start_device_flow(
        &self,
        auth_base: &str,
        client_id: &str,
    ) -> std::result::Result<crystalline_remote::DeviceFlowStart, RemoteError>;

    /// Runs a started device flow to completion, returning the access token.
    async fn run_device_flow(
        &self,
        auth_base: &str,
        client_id: &str,
        start: &crystalline_remote::DeviceFlowStart,
    ) -> std::result::Result<String, RemoteError>;

    /// Validates a token (freshly issued by a device flow, or a pasted
    /// personal access token), returning the signed-in login.
    async fn validate_token(
        &self,
        api_url: Option<&str>,
        token: &str,
    ) -> std::result::Result<String, RemoteError>;

    /// Starts a GitHub App's device-flow sign-in, which sends no scope (an
    /// App's permissions are its own). By default the same call as
    /// [`ConnectAuth::start_device_flow`], so a test double that only
    /// answers that one serves both.
    async fn start_app_device_flow(
        &self,
        auth_base: &str,
        client_id: &str,
    ) -> std::result::Result<crystalline_remote::DeviceFlowStart, RemoteError> {
        self.start_device_flow(auth_base, client_id).await
    }

    /// Runs a started device flow to completion, returning the whole grant:
    /// a GitHub App's user token comes with a refresh token and its expiry,
    /// which a link must keep. By default the token of
    /// [`ConnectAuth::run_device_flow`] with nothing else, the shape of a
    /// token that never expires.
    async fn run_device_flow_grant(
        &self,
        auth_base: &str,
        client_id: &str,
        start: &crystalline_remote::DeviceFlowStart,
    ) -> std::result::Result<crystalline_remote::UserTokenGrant, RemoteError> {
        let access_token = self.run_device_flow(auth_base, client_id, start).await?;
        Ok(crystalline_remote::UserTokenGrant {
            access_token,
            refresh_token: None,
            expires_at: None,
            refresh_expires_at: None,
        })
    }
}

/// The production [`ConnectAuth`]: delegates straight to
/// `crystalline_remote::github::auth`.
struct RealConnectAuth;

#[async_trait::async_trait]
impl ConnectAuth for RealConnectAuth {
    async fn start_device_flow(
        &self,
        auth_base: &str,
        client_id: &str,
    ) -> std::result::Result<crystalline_remote::DeviceFlowStart, RemoteError> {
        crystalline_remote::github::auth::start_device_flow(auth_base, client_id, Some("repo"))
            .await
    }

    async fn run_device_flow(
        &self,
        auth_base: &str,
        client_id: &str,
        start: &crystalline_remote::DeviceFlowStart,
    ) -> std::result::Result<String, RemoteError> {
        crystalline_remote::github::auth::run_device_flow(auth_base, client_id, start)
            .await
            .map(|grant| grant.access_token)
    }

    async fn validate_token(
        &self,
        api_url: Option<&str>,
        token: &str,
    ) -> std::result::Result<String, RemoteError> {
        crystalline_remote::github::auth::validate_token(api_url, token).await
    }

    async fn start_app_device_flow(
        &self,
        auth_base: &str,
        client_id: &str,
    ) -> std::result::Result<crystalline_remote::DeviceFlowStart, RemoteError> {
        crystalline_remote::github::auth::start_device_flow(auth_base, client_id, None).await
    }

    async fn run_device_flow_grant(
        &self,
        auth_base: &str,
        client_id: &str,
        start: &crystalline_remote::DeviceFlowStart,
    ) -> std::result::Result<crystalline_remote::UserTokenGrant, RemoteError> {
        crystalline_remote::github::auth::run_device_flow(auth_base, client_id, start).await
    }
}

/// A message from the engine to the daemon's file watcher: a domain root to
/// start or stop watching, raised when a domain registered after the daemon
/// started is first resolved (see `Engine::domain_entry`) or removed (see
/// [`Engine::forget_domain`]). Only the daemon's watcher task consumes these;
/// embedded stdio and standalone CLI commands never install a receiver.
#[derive(Debug, Clone)]
pub enum WatchEvent {
    /// Start watching this domain's root.
    Add(String, PathBuf),
    /// Stop watching this domain's root.
    Remove(String),
}

/// The middle of the sentence a write is refused with when it would create
/// a page or file only the previous host of a host move has, after the
/// host's name and before the domain. Public so a surface answers this
/// refusal with its own status (REST: 409).
pub const ONLY_ELSEWHERE: &str = ", which hosted this domain before; copy the domain folder over or restore it, then sync, or drop it with: crystalline sync --domain ";

/// A row [`Engine::refuse_only_elsewhere`] looks for: a Reflection page by
/// its path inside `reflections/`, an engram by its path in the domain, or a
/// file by its table and path.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ElsewhereRow<'a> {
    /// A Reflection page.
    Page(&'a str),
    /// An engram file, by its domain-relative path.
    Engram(&'a str),
    /// An engram attachment or a Reflection file.
    Asset(crystalline_index::AssetTable, &'a str),
}

/// Where a domain's engram content comes from and goes to: files on disk for a
/// file domain, or the database for a virtual domain. This is the one seam every
/// content mutation branches on; everything after `parse_engram` is shared (see
/// [`Engine::index_markdown`]).
pub(crate) enum ContentSource {
    /// A file domain rooted at this filesystem path.
    File {
        /// The tilde-expanded domain root.
        root: PathBuf,
    },
    /// A virtual domain whose engrams live only in the database.
    Virtual,
}

/// How many engram rows under `reflections/` a Reflection gate reads at
/// first. More than that is a pending switch, whose refusal names every
/// engram, so the rest is read too.
pub(crate) const UNDER_REFLECTIONS_PROBE: usize = 64;

/// What a Reflection gate asks the index of a domain's engram rows
/// ([`Engine::recorded_paths`]). The rule over it, in order: a folder spelled
/// twice holds the switch whatever the rows are; no row at all (`!any`) is an
/// empty index, where the files on disk decide; rows and none under the
/// folder is nothing pending, answered without a file read; otherwise the
/// rows under the folder are the ones the predicate is asked of, which gives
/// the answer the whole stamp map gave, since only paths under the folder
/// were ever asked.
#[derive(Debug, Default, Clone)]
pub(crate) struct RecordedPaths {
    /// Whether the index holds any base engram row of the domain.
    pub any: bool,
    /// The base engram rows under `reflections/`, in any letter case.
    pub under_reflections: Vec<String>,
}

impl RecordedPaths {
    /// Whether the fast path settles "nothing pending": rows recorded, none
    /// under the folder, and the folder spelled once. The index functions are
    /// never asked then, and must not be: they read an empty path list as an
    /// empty index and walk the disk, where a hand-written page with no id
    /// line counts as a pending engram. Blocking: lists the root's entries,
    /// and only when the rows leave the answer open to the spelling.
    pub(crate) fn nothing_pending(&self, root: &Path) -> bool {
        self.any
            && self.under_reflections.is_empty()
            && crystalline_core::reflection::reflection_folders(root).len() < 2
    }
}

/// What a Reflection gate remembers of one domain's engram rows (R83): the
/// index-derived part only, [`RecordedPaths`]. The switch, the folder's
/// spellings, the files' bytes, the home and the public URL are read fresh
/// on every gate. An entry answers while the domain's generation, its root
/// and its MANIFEST's length and modification time are the ones it was
/// filled under, and, on a database other instances share, for
/// [`crate::changes::VISIBILITY_TTL`] at most.
#[derive(Debug)]
struct PendingEntry {
    /// The domain's generation read before the rows were: a write announced
    /// while they were read has moved it on already, so the entry is stale
    /// from the start rather than wrong.
    generation: u64,
    root: PathBuf,
    /// The MANIFEST's `(len, mtime_ns)`, `None` when it could not be read.
    manifest: Option<(u64, i64)>,
    at: std::time::Instant,
    /// Whether the store is shared with other instances, read with the rows.
    shared: bool,
    /// The domain's index row id, read under the same lock as the rows: the
    /// gate's [`Engine::require_reflection`] answers it without the store.
    domain_id: DomainId,
    recorded: RecordedPaths,
}

/// The MANIFEST's length and modification time in nanoseconds, the key a
/// remembered entry is held to. One `stat`.
fn manifest_stamp(root: &Path) -> Option<(u64, i64)> {
    let meta = std::fs::metadata(root.join("MANIFEST.md")).ok()?;
    let nanos = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some((meta.len(), i64::try_from(nanos).unwrap_or(i64::MAX)))
}

/// The two signals of `Engine::hold_next_room_screen_until`,
/// `Engine::hold_next_apply_until` and
/// `Engine::hold_next_proposal_record_until`.
#[cfg(any(test, feature = "testing"))]
struct RoomScreenGate {
    entered: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

/// The local changes a walk of a team domain's folder counted, for the
/// daemon's status. `origin_status` (also behind Fluid's sync card), the
/// change list, one change of it, a discard and the check of an automation run
/// note one. A share, its preview, the plan of the team marker and
/// `unshared_work_by` note none: a share compares with another base and may
/// take selected files only.
struct WalkCount {
    /// The folder that was walked: a count of another one says nothing.
    root: PathBuf,
    changes: usize,
    /// When the walk began, which tells the later of two walks; a wall clock
    /// can be set back.
    began: Instant,
    /// The same moment for people.
    at: Stamp,
}

/// The shared service engine.
pub struct Engine {
    store: Arc<StoreLock<dyn Store>>,
    // The reads that need no writer guard: the store's read connections, or
    // the writer under its lock when it has none. See `Engine::reader`.
    reader: Arc<dyn ReadStore>,
    // The effective config: the file config with the environment overlay
    // applied. Every runtime read goes through this, so the ~30 read sites stay
    // untouched by the file/effective split. Behind a lock (not an immutable
    // snapshot) so `configure` can update a setting and every later read
    // (including a concurrent one) sees it, mirroring the
    // `discovered_domains`/`provider` interior-mutability pattern below.
    config: std::sync::RwLock<GlobalConfig>,
    // The persisted file config, the truth `persist_config` writes back. Kept
    // apart from `config` so an environment value never bakes itself into
    // `config.yaml`: `configure show` and `set`/`unset` read and mutate this,
    // and the effective `config` above is recomputed from it plus the overlay.
    // The lock order is always `file_config` then `config`.
    file_config: std::sync::RwLock<GlobalConfig>,
    // The parsed environment overlay layered on top of `file_config` to produce
    // `config`. Empty by default (the standalone construction path and every
    // existing test); the daemon and the standalone loader install the real one
    // via `with_env_overlay`.
    overlay: EnvOverlay,
    // The `--config` override this engine was started with, so a domain
    // registered after startup (`domain add` only ever touches the file on
    // disk) can be found by re-reading the same file. See `refresh_domain`.
    config_path: Option<PathBuf>,
    // Reads that file again after the start, for every caller that goes on
    // without it on an error, and keeps the log of its failures. Behind an
    // `Arc` for the reads that run on the blocking pool.
    config_reader: Arc<ConfigReader>,
    // Where `persist_config` writes. `None` is the config file at
    // `config_path` (or the default global path), as it always was; a
    // `PersistedConfig::Document` keeps `file_config` in a database document
    // instead. Set with `with_persisted`.
    persisted: Option<crate::persisted::PersistedConfig>,
    // The read-only `config.yaml` under the document, in document mode only:
    // `config` is the overlay applied to this with `file_config` merged on
    // top. `None` in file mode, where `file_config` is the whole truth.
    config_base: Option<GlobalConfig>,
    // Domains discovered by re-reading the global config after startup,
    // layered on top of the immutable `config` snapshot taken at construction.
    // The full entry is kept (kind plus optional path) so a virtual domain
    // added mid-session is served from the database, not mistaken for a file
    // domain with an empty root.
    discovered_domains: std::sync::RwLock<HashMap<String, DomainEntry>>,
    // The names that were freed here since the last look at the config file.
    // `None` until a look is started, so nothing collects them where none
    // runs; each look empties it. See `Engine::note_freed_name`.
    freed_names: std::sync::Mutex<Option<HashSet<String>>>,
    // Told about domains discovered this way so the daemon's watcher can pick
    // them up without a restart. `None` outside the daemon.
    watch_tx: Option<tokio::sync::mpsc::UnboundedSender<WatchEvent>>,
    // The channel a background embed worker listens on, so long-running verbs
    // schedule an embed pass there instead of running it inline and blocking
    // the caller on the model. `None` when no worker is wired (standalone
    // one-shot commands and most tests), which keeps the inline pass.
    embed_tx: Option<tokio::sync::mpsc::UnboundedSender<()>>,
    // One embedding pass at a time, whoever asks: the worker, a verb that just
    // wrote, the daemon's startup task or the self-heal tick. See [`EmbedGate`].
    embed_gate: Arc<std::sync::Mutex<EmbedGate>>,
    // The background embedding pass's breaker and rate cap. See
    // [`crate::embed_pace`].
    embed_pace: Arc<std::sync::Mutex<crate::embed_pace::Pace>>,
    // The channel the contradiction worker listens on. `None` outside the
    // daemon, where nothing scores.
    contradiction_tx: Option<tokio::sync::mpsc::UnboundedSender<()>>,
    // One contradiction pass at a time. See [`ContradictionGate`].
    contradiction_gate: Arc<std::sync::Mutex<ContradictionGate>>,
    // Pending per domain, the settled digests and the last error.
    contradiction_state: std::sync::Mutex<ContradictionState>,
    // The NLI model, loaded lazily and dropped after ten idle minutes.
    scorer: std::sync::Mutex<Option<LoadedScorer>>,
    // How a scorer is built; a test seam, the real loader otherwise.
    scorer_loader: ScorerLoader,
    // Set once the off switch has cleared the stored scores and line vectors
    // in this process, and unset by every change of `evolve.contradictions`:
    // so the first off pass after a start clears what a setting changed while
    // the daemon was down left behind, and later off passes cost nothing.
    contradiction_data_cleared: std::sync::atomic::AtomicBool,
    // Set once a full sync has claimed the file domains this instance hosts.
    // On a shared database the off switch clears only those, so it waits for
    // this: an off pass before it would clear none and latch the flag above.
    // The sync that sets it asks for the off pass. See
    // `Engine::clear_contradiction_data_once`.
    file_hosting_known: std::sync::atomic::AtomicBool,
    // Set once the line vectors of every other embedding model were deleted
    // in this process; the model cannot change without a restart.
    line_vectors_model_pruned: std::sync::atomic::AtomicBool,
    // A test seam like `detection_walks`: how many times the contradiction
    // pass has parsed a domain's engrams. A settled domain is skipped, and a
    // skip is invisible in the outcome. See `Engine::contradiction_fact_walks`.
    #[cfg(any(test, feature = "testing"))]
    contradiction_fact_walks: std::sync::atomic::AtomicU64,
    // The same for the engrams such a parse read: an engram whose content
    // sha is in the fact cache is not read. See
    // `Engine::contradiction_fact_loads`.
    #[cfg(any(test, feature = "testing"))]
    contradiction_fact_loads: std::sync::atomic::AtomicU64,
    // A test seam like `contradiction_fact_loads`: how many times a
    // Reflection path loaded more of a domain's engram rows than the gate's
    // probe. See `Engine::recorded_path_loads`.
    #[cfg(any(test, feature = "testing"))]
    recorded_path_loads: std::sync::atomic::AtomicU64,
    // The same for every load of a Reflection's pages with their text, the
    // rows `Engine::all_threads` reads. See `Engine::reflection_text_loads`.
    #[cfg(any(test, feature = "testing"))]
    reflection_text_loads: std::sync::atomic::AtomicU64,
    // How many times an automation status or run worked out what is due
    // (`Engine::loop_work`). See `Engine::due_detections`.
    #[cfg(any(test, feature = "testing"))]
    due_detections: std::sync::atomic::AtomicU64,
    // The one permit for the heavy work of the evolve sweeps, and the way to
    // the blocking pool. See `sweep_gate`.
    sweep_gate: sweep_gate::SweepGate,
    // How many reads of page texts the page clocks made (one per bulk read
    // or per page). See `Engine::page_text_reads`.
    #[cfg(any(test, feature = "testing"))]
    page_text_reads: std::sync::atomic::AtomicU64,
    // How many times a caller's visibility was folded rather than recalled
    // from the call's memo. See `Engine::visibility_folds`.
    #[cfg(any(test, feature = "testing"))]
    visibility_folds: std::sync::atomic::AtomicU64,
    // Per domain, a number every announced change of its base engram rows
    // (an `engram` event that is no draft, a `domain` event) and every
    // registration change moves on. Never reset or removed, so an entry
    // filled under an old number can never match again. See
    // `Engine::bump_reflection_generation`.
    reflection_generations: std::sync::Mutex<HashMap<String, u64>>,
    // What the Reflection gate read of each domain's engram rows, under the
    // generation above (R83). See `PendingEntry`.
    pending_cache: std::sync::Mutex<HashMap<String, PendingEntry>>,
    // What the contradiction walk parsed of each engram, per domain and path,
    // keyed by the content sha it was read at, so a walk reads only the
    // engrams whose stamp moved. Memory only, never written to the database;
    // cleared when the check is switched off or its setting changes. See
    // `Engine::contradiction_facts`.
    contradiction_facts_cache:
        std::sync::Mutex<HashMap<DomainId, HashMap<String, contradictions::CachedFact>>>,
    // The same for walks of the contradiction pass, parsed or not, so a test
    // can see a worker that keeps asking.
    #[cfg(any(test, feature = "testing"))]
    contradiction_walks: std::sync::atomic::AtomicU64,
    // The date the contradiction check reads validity against, set by a
    // test to move a day on without waiting for one. See
    // `Engine::set_contradiction_today`.
    #[cfg(any(test, feature = "testing"))]
    contradiction_today_override: std::sync::Mutex<Option<Day>>,
    // What the last successful embedding-model load pruned from the model
    // cache, so `ctl status` after a start says what that start freed. Empty on
    // every install that had nothing to prune, which is every install that
    // never changed model.
    model_cache_pruned: std::sync::RwLock<Vec<(String, u64)>>,
    // Swappable so the daemon can build the (possibly downloading) provider in the
    // background without blocking readiness or text search.
    // Always a `MeasuredProvider`, so every call is measured.
    provider: std::sync::RwLock<Option<Arc<dyn EmbeddingProvider>>>,
    // The provider's configured name for the metrics. Fixed at construction
    // like `model_id`: a changed setting needs a restart.
    provider_name: String,
    model_id: String,
    chunk_params: ChunkParams,
    // When true the content-mutating methods refuse early with
    // `EngineError::ReadOnly`. Set at construction from the effective mode
    // (explicit flag or `service.read_only`). Index maintenance is unaffected.
    read_only: bool,
    /// The domains a sync compares after a parser change right now, so a
    /// second sync of one does not compare it again beside the first.
    reparsing: std::sync::Mutex<HashSet<String>>,
    /// The domains whose last reparse left engrams out and so no stamp, by
    /// name, in memory: a restart compares them again.
    reparse_waits: std::sync::Mutex<HashMap<String, sync::ReparseWait>>,
    /// The effective `auth.mcp` the daemon resolved from the address its HTTP
    /// endpoint binds, or `None` for an engine with no door (the CLI, tests
    /// that never pin it), which answers from the configured address.
    auth_mcp_pinned: Option<crystalline_core::config::McpAuth>,
    // A test seam: when armed, the next source edit fails on its far side,
    // once. See `Engine::fail_next_source_edit`.
    // Compiled only into a test build (`cfg(test)` for this crate's unit tests,
    // the `testing` feature for its integration tests), so a released binary
    // carries neither the flag nor the branches that read it.
    // A test counter: how many prune statements the embed pass has sent to
    // the store. The prune's whole point is the statements it does NOT send, and
    // a skipped scan is invisible from the outside. See
    // `Engine::prune_statements_issued`.
    #[cfg(any(test, feature = "testing"))]
    prune_statements: std::sync::atomic::AtomicU64,
    // Another counter: how many detection walks a team domain's change list has paid
    // for. A walk reads and hashes every file in the domain, and answering a
    // diff from one walk rather than one per changed file is invisible in the
    // JSON, which is byte for byte the same either way. See
    // `Engine::detection_walks`.
    #[cfg(any(test, feature = "testing"))]
    detection_walks: std::sync::atomic::AtomicU64,
    #[cfg(any(test, feature = "testing"))]
    fail_next_source_edit: std::sync::atomic::AtomicBool,
    // When armed, the next change of a page's confirmations after its write
    // or move fails once. See `Engine::fail_next_disclosures`.
    #[cfg(any(test, feature = "testing"))]
    fail_next_disclosures: std::sync::atomic::AtomicBool,
    // When armed, the next put-back of a draft start record fails once. See
    // `Engine::fail_next_start_restore`.
    #[cfg(any(test, feature = "testing"))]
    fail_next_start_restore: std::sync::atomic::AtomicBool,
    // When armed, the next convergence pass fails at its start, once. See
    // `Engine::fail_next_convergence`.
    #[cfg(any(test, feature = "testing"))]
    fail_next_convergence: std::sync::atomic::AtomicBool,
    // A stopwatch: when armed, the pass's next drop of a draft sleeps this many
    // milliseconds before it takes the draft lock. See
    // `Engine::hold_next_convergence_drop`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_convergence_drop: std::sync::atomic::AtomicU64,
    // How many drops the hold above lets pass before the one it holds.
    #[cfg(any(test, feature = "testing"))]
    hold_convergence_drop_skip: std::sync::atomic::AtomicU64,
    // When armed, the pass's next save of a moved start after a merge fails
    // once. See `Engine::fail_next_merge_start`.
    #[cfg(any(test, feature = "testing"))]
    fail_next_merge_start: std::sync::atomic::AtomicBool,
    // When armed, a resolve's next settle of the deletion half of a move
    // fails once. See `Engine::fail_next_half_settle`.
    #[cfg(any(test, feature = "testing"))]
    fail_next_half_settle: std::sync::atomic::AtomicBool,
    // When armed, a fold runs each of these once at the step it names. See
    // `Engine::at_next_fold_step`.
    #[cfg(any(test, feature = "testing"))]
    fold_hooks: std::sync::Mutex<Vec<(FoldStep, FoldHook)>>,
    // When armed, the pass runs this once between deciding that a draft file
    // has landed and taking its lock. See `Engine::before_next_file_settle`.
    #[cfg(any(test, feature = "testing"))]
    file_settle_hook: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    // When armed, the next resolution of a share's credential answers that the
    // caller connected no personal identity, once. See
    // `Engine::refuse_next_personal_credential`.
    #[cfg(any(test, feature = "testing"))]
    refuse_next_personal_credential: std::sync::atomic::AtomicBool,
    // When armed, the next rename-question scan fails once. See
    // `Engine::fail_next_rename_scan`.
    #[cfg(any(test, feature = "testing"))]
    fail_next_rename_scan: std::sync::atomic::AtomicBool,
    // Beside it: when armed, the next swap a move's rewrite of a virtual
    // linker makes loses as if another writer had won, once, and is retried.
    // See `Engine::lose_next_relink_swap`.
    #[cfg(any(test, feature = "testing"))]
    lose_next_relink_swap: std::sync::atomic::AtomicBool,
    // A seam that is a stopwatch rather than a failure: when armed, the
    // next edit of a draft sleeps this many milliseconds between reading the
    // draft and writing it back, holding whatever it holds. See
    // `Engine::hold_next_draft_edit`, and the same compile-out applies.
    #[cfg(any(test, feature = "testing"))]
    hold_next_draft_edit: std::sync::atomic::AtomicU64,
    // When armed, a discard of a draft waits this many milliseconds between
    // its first look at the draft and its draft lock, once. See
    // `Engine::hold_next_discard`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_discard: std::sync::atomic::AtomicU64,
    // A clock rather than a gate: when set, the automation verbs read this
    // time as now, so a test moves a lease past its stale time or a status
    // read to the next day. See `Engine::set_automation_now`.
    #[cfg(any(test, feature = "testing"))]
    automation_now: std::sync::Mutex<Option<OffsetStamp>>,
    // What each loop's trigger webhook last did on each domain, as the
    // daemon's trigger task records it. Kept in memory: a restart forgets
    // it, and the next send writes it again. See `Engine::record_delivery`.
    automation_deliveries: std::sync::Mutex<
        HashMap<(String, crystalline_core::automation::Loop), automation::DeliveryRecord>,
    >,
    // The lease takes of each agent of the loops in the last window, so an
    // agent cannot take leases faster than a run needs them. In memory: a
    // restart forgets it. See `automation::AgentTakes`.
    agent_takes: automation::AgentTakes,
    // A seam that is a gate rather than a stopwatch: when armed, the next move
    // or delete of a Reflection signals `entered` after its live-room screen,
    // then waits for `release` before it takes the page lock. See
    // `Engine::hold_next_room_screen_until`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_room_screen: std::sync::Mutex<Option<RoomScreenGate>>,
    // A gate: when armed, the next domain a full sync walks
    // signals `entered` between its scan and its apply, then waits for
    // `release`. See `Engine::hold_next_apply_until`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_apply: std::sync::Mutex<Option<RoomScreenGate>>,
    // A gate: when armed, the next reparse of a file domain signals
    // `entered` before it starts, then waits for `release`. See
    // `Engine::hold_next_reparse_until`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_reparse: std::sync::Mutex<Option<RoomScreenGate>>,
    // A gate: when armed, the next share that opened or amended a proposal
    // signals `entered` before it records what the proposal holds of each
    // draft, then waits for `release`. See
    // `Engine::hold_next_proposal_record_until`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_proposal_record: std::sync::Mutex<Option<RoomScreenGate>>,
    // A gate: when armed, the next try of an edit's live arm, or an
    // overwrite's, signals `entered` after it looked at the room and computed
    // its target, then waits for `release` before it composes. See
    // `Engine::hold_next_live_compose_until`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_live_compose: std::sync::Mutex<Option<RoomScreenGate>>,
    // A gate: when armed, the next fenced Reflection row commit signals
    // `entered` after its files are written and before it reads the host
    // lock, then waits for `release`. See `Engine::hold_next_row_fence_until`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_row_fence: std::sync::Mutex<Option<RoomScreenGate>>,
    // A gate: when armed, the next skill write that took the domain's skill
    // name lock signals `entered` after its check and waits for `release`
    // before it writes. See `Engine::hold_next_skill_check_until`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_skill_check: std::sync::Mutex<Option<RoomScreenGate>>,
    // A gate: when armed, the next manager fallback that
    // `Engine::writes_manifest_as_manager` lets through signals `entered`
    // after its answer and waits for `release` before it returns. See
    // `Engine::hold_next_manager_admission_until`.
    #[cfg(any(test, feature = "testing"))]
    hold_next_manager_admission: std::sync::Mutex<Option<RoomScreenGate>>,
    // The effective `skills.serve` value, snapshotted while this engine is
    // built and never re-read. See `Engine::skills_serve` for why it is frozen
    // and `Engine::with_env_overlay` for why the snapshot is taken twice.
    skills_serve: crystalline_core::config::SkillsServe,
    // This instance's stable id for shared-database collaboration, or empty when
    // collaboration is off (standalone commands and the embedded stdio stack).
    // Only a non-empty id claims host locks, scopes embedding and refuses a
    // non-host sync; the `serve` daemon sets it via `with_instance_id`.
    instance_id: String,
    // The name this instance shows people, recorded with the host lock as its
    // label (`crystalline_index::instance_label`): the host of
    // `service.public_url`, else the machine's hostname, set by
    // `with_instance_label`; the instance id when nothing named it.
    label: String,
    // The label this instance's latest claim or heartbeat resolved
    // (`crystalline_index::instance_label`), which the heartbeat writes on
    // every lock it renews, so one instance shows one label.
    resolved_label: std::sync::Mutex<Option<String>>,
    // The file domains this instance currently hosts, name to id, populated by a
    // successful `claim_domain_host` and renewed by the heartbeat timer. Drives
    // embed scoping, heartbeat renewal and graceful release.
    hosted: std::sync::RwLock<HashMap<String, DomainId>>,
    // Whether the store is shared with other instances, read once: it is a
    // property of the backend, fixed for the store's lifetime, so a gate
    // that only needs it takes no store lock after the first.
    shared_database: std::sync::OnceLock<bool>,
    // Whether this engine is a one-shot command on a shared database
    // (`Engine::with_one_shot_instance_id`): it sends no heartbeat, so it
    // gives back after each walk the host locks it took for it, and it never
    // claims a domain to serve its Reflection (`Engine::is_one_shot`). A
    // daemon and the embedded MCP stack keep theirs and heartbeat them.
    one_shot: bool,
    // The domains whose lock this one-shot engine claimed for a walk, given
    // back after it (`Engine::release_taken_hosts`).
    taken: std::sync::Mutex<HashSet<String>>,
    // What this engine keeps of each host claim it acquired, by domain name:
    // the claim's token, which a release compares before it deletes, and
    // for a one-shot command the live claim of this same id it replaced.
    leases: std::sync::Mutex<HashMap<String, crystalline_index::HostLease>>,
    // The heartbeat interval and stale threshold, seconds. Defaults 30 and 90,
    // overridable via `CRYSTALLINE_HEARTBEAT_SECS`/`CRYSTALLINE_STALE_SECS` (a
    // short threshold makes multi-instance stale-takeover verification fast).
    heartbeat_secs: i64,
    stale_secs: i64,
    // When this engine last finished a sync of each domain, RFC 3339, by
    // domain name. The index stamps a domain only when a sync changed it
    // (`Store::record_sync`), so an idle domain's stored stamp stays where
    // it was; the domain listing shows the newer of the two.
    last_synced: std::sync::Mutex<HashMap<String, String>>,
    // What the generated `index.md` refresh of each file domain remembers
    // between passes, by domain name, behind a per-domain lock: one refresh
    // of a domain runs at a time, so a pass that started first can never
    // finish last and write an older listing. See `refresh_index_files`.
    index_memos:
        std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<crate::index_files::ListingMemo>>>>,
    // The digests of each team domain's files by domain name, so a status
    // reads only what changed since the last walk. In memory only: the first
    // report after a start asks the index what it knows. See `walks_of` and
    // `report_walks_of`.
    digest_memories:
        std::sync::Mutex<HashMap<String, Arc<crystalline_remote::digests::DigestMemory>>>,
    // The local changes the last `origin_status`, change list, discard or
    // automation check of each team domain counted, by domain name; a share
    // leaves none (see `WalkCount`). In memory only. The daemon's status shows
    // them instead of walking the folder itself. See `note_walk_count`.
    walk_counts: std::sync::Mutex<HashMap<String, WalkCount>>,
    // Per-domain lock serializing `origin_add`, `origin_update` and
    // `origin_status` against each other for one domain, so a connect and a
    // pull racing on the same domain never interleave. Created lazily, one
    // `tokio::sync::Mutex` per domain name ever operated on; held across the
    // whole call rather than reasoning about which sub-step actually needs
    // it, simplest and cheap since these calls are already rare and short.
    origin_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    // The share of each domain this process ran last, running or ended, by
    // domain name: one share per domain at a time. In memory only, so a
    // restart forgets them. See `share_job`.
    share_jobs: std::sync::Mutex<HashMap<String, share_job::JobSlot>>,
    // How long `POST /sync/share` waits for its share before it answers
    // 202. `share_job::SHARE_WAIT` unless a test chose another.
    share_wait: std::time::Duration,
    // Per-file lock serializing the checksum-guarded verbs against each other
    // for one file on disk, keyed by absolute path. See `Engine::write_lock`
    // for what it protects and why a compare-then-write without it is a race
    // two browser tabs can reach. Created lazily, one `tokio::sync::Mutex` per
    // file being written through those verbs; an entry nobody holds or waits
    // on is pruned (see `WriteLocks`).
    write_locks: std::sync::Mutex<WriteLocks>,
    // One engram move at a time in this process. A move gathers the engrams
    // that link it before it writes and rewrites them after, so two moves
    // that link each other could each rewrite a file the other one had just
    // moved away. See `Engine::move_engram_as`.
    move_lock: tokio::sync::Mutex<()>,
    // How many moves wait for `move_lock` right now, for a test to see that
    // a move is queued there rather than sleep and hope.
    #[cfg(any(test, feature = "testing"))]
    moves_waiting: std::sync::atomic::AtomicUsize,
    // A fixed provider used by every origin operation instead of the
    // production per-operation `GitHubProvider` build, for tests: an engine
    // built this way never reads config or the token store to decide who to
    // talk to, and `origin_status`'s connection block reflects the injected
    // provider's own identity rather than a real, untestable OS credential
    // store. Production code never sets this.
    origin_provider_override: Option<Arc<dyn Provider>>,
    // The GitHub login the injected provider stands in as, for tests that need
    // a share to record an author (`Proposal::author_login`): a mock has no
    // credential behind it, so the login it would have carried is supplied
    // beside it. `None` - the default, and what every test that does not care
    // leaves it as - reads exactly as an instance whose credential names
    // nobody. Production code never sets this either.
    origin_provider_override_login: Option<String>,
    // The GitHub App this instance runs, read from the environment or the App
    // store on the first origin operation that needs a credential (see
    // `Engine::github_app_slot`). With no App it stays `Absent` and every
    // provider is built from the instance credential exactly as before.
    github_app: std::sync::RwLock<github_app::AppState>,
    // The clock the App memory measures a failed keychain read against;
    // `Instant::now` outside tests (see `Engine::with_app_clock`).
    app_clock: github_app::AppClock,
    // The clock a GitHub web-flow link's pending state is aged by;
    // `Instant::now` outside tests (see `Engine::with_link_clock`).
    link_clock: github_app::AppClock,
    // The single-use links an agent session handed its person, keyed by
    // nonce and aged on the link clock (see `Engine::mint_github_link`).
    github_link_invites: std::sync::Mutex<github::LinkInvites>,
    // Test-only: answers the App store read in place of the keychain and the
    // file, so a test can stage a keychain that fails and then recovers.
    #[cfg(any(test, feature = "testing"))]
    app_store_lookup: Option<github_app::AppLookupFn>,
    // The Reflections marked for their backup commit, in memory: a restart
    // before a due backup loses the mark, and the next change marks it again
    // and commits both (the backup diffs the whole folder).
    backup_marks: crate::reflection_backup::BackupMarks,
    // The Reflections whose restore from the backup branch is due, with the
    // wait after a failed attempt (`Engine::reflection_restore_tick`).
    restore_marks: crate::reflection_backup::BackupMarks,
    // The Reflections whose restore question could not be settled (the
    // home check failed, or a marker sits on an instance that is not the
    // home), with the moment the restore pass may look again.
    restore_idle: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    // The error of the last failed restore attempt, by domain, until one
    // lands or the restore is skipped: `crystalline status` shows it.
    restore_errors: std::sync::Mutex<std::collections::HashMap<String, String>>,
    // The Reflections whose restore question is settled for good (a
    // finished restore, a backup made here, a skip), so the gate asks the
    // disk nothing more for them.
    restore_settled: std::sync::Mutex<std::collections::HashSet<String>>,
    // What the takeovers of a Reflection from another server keep in memory
    // (`Engine::start_reflection_takeover`).
    takeovers: reflection_takeover::Takeovers,
    // The background jobs that fail for a while, by domain: one WARN when a
    // domain starts failing, an hourly reminder, one INFO when it recovers.
    origin_poll_failures: FailureWatch,
    backup_failures: FailureWatch,
    restore_failures: FailureWatch,
    move_failures: FailureWatch,
    host_renew_failures: FailureWatch,
    pub(crate) coedit_save_failures: FailureWatch,
    team_record_failures: FailureWatch,
    origin_state_failures: FailureWatch,
    // The engram files the syncs could not read, by domain and path, so a
    // broken file warns once while it stays broken, not on every sync
    // (`SyncReport::log_failed`).
    unreadable_engrams: crystalline_core::log_limit::FailureTrack,
    // Per domain, the pages its last backup held back because they cite a
    // domain fewer people may read (`Engine::reflection_backup_held_back`).
    backup_held: std::sync::Mutex<HashMap<String, Vec<String>>>,
    // The domains whose Reflection backup was skipped because their GitHub
    // repository is archived, so the tick says so once per process.
    backup_archived_logged: std::sync::Mutex<HashSet<String>>,
    // The pages (domain, page) a backup sent only because
    // `reflection.backup_sources` is `full`, so the tick warns once per page
    // per process (`Engine::sent_only_under_full`).
    backup_full_logged: std::sync::Mutex<HashSet<(String, String)>>,
    /// What the last complete walk of each domain saw of its Reflection:
    /// `None` when it was not in effect, else its threads files by page,
    /// with the checksum last seen or written. The next complete walk
    /// compares its own with it ([`Engine::walk_threads_changes`]). Threads
    /// have no stamp, so this is how a full walk tells a changed threads
    /// file from one the engine wrote itself. No entry at all: no walk since
    /// this engine started.
    reflection_walks: std::sync::Mutex<HashMap<String, Option<BTreeMap<String, String>>>>,
    // What the freshness clocks read of each page's text, by domain, then
    // path, with the checksum it was read at (`freshness::PageFacts`): a
    // status poll reads the page stamps and fetches the text only of a page
    // whose checksum moved.
    page_facts: freshness::FactsMemo,
    // Overrides where per-domain origin state (the base snapshot, conflict
    // records, `state.json`) is read and written, for tests: `None` means the
    // real `crystalline_core::config::origin_state_dir`, a real machine path
    // no test may touch.
    origins_dir_override: Option<PathBuf>,
    // Overrides the state directory the overlay journal is read and written
    // under, for tests: `None` means the real
    // `crystalline_core::config::state_dir`, a real machine path no test may
    // touch - and the journal sweeps are recursive deletes under it, so a test
    // engine that reaches a removal path must set this.
    state_dir_override: Option<PathBuf>,
    // The `configure` tool's connect actions: production always resolves a
    // fresh `RealConnectAuth`; tests inject a fake so the pending-connect
    // state machine runs with no real device flow or network access.
    connect_auth: Arc<dyn ConnectAuth>,
    // The one in-flight device-flow sign-in this engine is tracking, if any.
    // See `PendingConnect` and `Engine::start_device_connect`.
    pending_connect: std::sync::Mutex<Option<PendingConnect>>,
    // Forces the GitHub token store to a plain file under this directory
    // instead of the real OS keychain, for tests: connect and configure tests
    // must never read, write or prompt for the developer's actual credential
    // store. `None` (production) resolves through `TokenStore::resolve_and_load`
    // and `save_resolving`, cached per process in `github_tokens`.
    token_store_dir_override: Option<PathBuf>,
    // A process-lifetime cache of the resolved GitHub token store and the
    // token it holds, keyed by credential identity and token host (see
    // `credential_cache_key`: the instance credential and every personal one
    // get their own slot per host). The point is that one machine reads its
    // OS keychain at most once per process: the first `github_credential`
    // touch for a host performs the single keychain read and every later one
    // is served from here, so a daemon polling N team domains prompts the
    // keychain once, not once per domain per tick. A std (not tokio) mutex on
    // purpose: the critical section never awaits, and holding the lock across
    // that one keychain read single-flights concurrent first touches into a
    // single prompt rather than a race of N. Only present-token outcomes are
    // cached (an entry existing means a token exists); a `None` stays live so
    // a `connect` landing later - in this process or a standalone CLI writing
    // the same keychain item - is picked up on the very next call.
    github_tokens: Arc<std::sync::Mutex<HashMap<String, CachedGithub>>>,
    // Personal tokens a status read did not find, and when: see
    // `Engine::personal_token_for_report`.
    github_tokens_missing: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    // One lock per account whose App user token is being refreshed, so two
    // shares that find it expiring refresh it once: GitHub spends a refresh
    // token on use, and a second exchange of the same one would be refused
    // and cost the person their token. See `Engine::personal_user_token`.
    personal_refresh: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Held across a personal token's check and save, and across a sweep's
    /// delete, so a save that passed its check ends before a sweep looks.
    token_writes: Arc<tokio::sync::Mutex<()>>,
    // The background origin poller's observable state: every domain's poll
    // schedule and most recent result, plus the poller's one shared
    // rate-limit pause. Always present (not an `Option`), whether or not
    // `run_origin_poller` is actually spawned, so `status_report`'s offline
    // `origins` block reads the same field in a daemon or a one-shot
    // standalone engine alike; it simply stays at its empty default when no
    // poller ever ticks.
    origin_poller: poller::OriginPollerState,
    // The routing bullets of every virtual domain, keyed by domain name, cached
    // for the SYNC `routing_text` path. A virtual domain's bullets live in the
    // database (its MANIFEST engram), so they cannot be read from `routing_text`
    // without an await; this cache is recomputed off the async path by
    // `refresh_routing_cache` at each MCP connection's initialize and after every
    // virtual-source write, and read here under the lock. Empty at construction
    // and for an engine that never serves MCP.
    routing_virtual: std::sync::RwLock<BTreeMap<String, Vec<String>>>,
    // The virtual domains whose MANIFEST row says `read_only: on`, filled in
    // the same pass as `routing_virtual` (`reload_virtual_manifests`). A file
    // domain is never in here: its flag is read off `MANIFEST.md` on demand.
    virtual_read_only: std::sync::RwLock<BTreeSet<String>>,
    // The compact-line hint (the first Scope sentence) of every virtual domain
    // that has one, filled in the same pass as `routing_virtual`.
    routing_virtual_hints: std::sync::RwLock<BTreeMap<String, String>>,
    // The name table over every registered domain: local names, the canonical
    // names MANIFESTs declare and machine-local aliases, each resolved to one
    // local name. Rebuilt from the registrations when `names_stale` is set and
    // read everywhere else, so a lookup never touches the store. Never held
    // while `store` or `config` is taken: the Arc is cloned out first. See
    // `Engine::name_table`. Stored with the generation of the build that made
    // it, so a slower build that started earlier never overwrites a newer one.
    names: std::sync::RwLock<(u64, Arc<crystalline_core::names::NameTable>)>,
    // The ticket every table build takes before it reads its inputs; see
    // `names` above.
    names_generation: std::sync::atomic::AtomicU64,
    // Set when a registration or a declared name may have changed; the next
    // `Engine::name_table` rebuilds. Starts `true`, so the first lookup builds.
    names_stale: std::sync::atomic::AtomicBool,
    // Whether `virtual_domain_names` below has been read from the store at
    // least once. A verb's first lookup reads it when nothing else has (a
    // one-shot command, a REST request before any MCP connection).
    virtual_names_loaded: std::sync::atomic::AtomicBool,
    // Each virtual domain's declared valid `domain_name`, keyed by local name.
    // A virtual MANIFEST lives in the database, so the sync table build cannot
    // read it; `Engine::refresh_names` reads it in the same pass that caches
    // the routing bullets above.
    virtual_domain_names: std::sync::RwLock<BTreeMap<String, String>>,
    // The test seam for the spelling push: how many times it replaced the
    // index's spellings. See `Engine::spelling_replaces_issued`.
    #[cfg(any(test, feature = "testing"))]
    spelling_replaces: std::sync::atomic::AtomicU64,
    // The test seam for the spelling push's faults. See
    // `Engine::set_spelling_push_fault`.
    #[cfg(any(test, feature = "testing"))]
    spelling_push_fault: std::sync::Mutex<Option<names::SpellingPushFault>>,
    // The test seam for the granted-name check on an unjoined edit or save:
    // how many times it reached the accounts store. See
    // `Engine::granted_name_checks_run`.
    #[cfg(any(test, feature = "testing"))]
    granted_name_checks: std::sync::atomic::AtomicU64,
    // The test seam for the name adoption: how many times it ran. See
    // `Engine::adoptions_run`.
    #[cfg(any(test, feature = "testing"))]
    adoptions: std::sync::atomic::AtomicU64,
    // A live view of what this engine is doing (sync, embed, reindex), fed by
    // RAII guards from the maintenance operations and read by `status_report`'s
    // activity block. Behind an `Arc` so a guard owns its own handle and a
    // panicking or early-returning operation still clears its entry on drop.
    activity: Arc<std::sync::Mutex<ActivityState>>,
    // Every open `subscriptions/listen` stream that accepted the tools
    // category, so a `configure` call that moves the tool list can announce it
    // to whoever asked to hear about it. It lives here rather than on the MCP
    // handler because over streamable HTTP rmcp builds a fresh handler per
    // request and the engine is the only thing the subscriber and the flipper
    // share; see `crate::subscribers`.
    list_subscribers: Arc<crate::subscribers::ListSubscribers>,
    // Every change the store commits, announced once, for `GET /api/v1/events`
    // to stream. On the engine for the reason `list_subscribers` is: the
    // watcher, the verbs, a room's save, a pull and a discard share nothing
    // else with the route. See `crate::changes`.
    changes: crate::changes::ChangeBus,
    // Serializes a domain registration against a domain removal, for the
    // whole of each: `Engine::unregister_domain` holds it across its sweep and
    // its tail, and the REST create holds it across its own registration
    // (`RestState::domain_admin` delegates here). It lives on the engine
    // rather than on one surface's state because MCP and REST reach the same
    // verbs and a lock held by only one of them serializes only that one.
    // What it does NOT close is the bare `domain_add_*`/`origin_add` verbs,
    // which take no lock of their own; see `Engine::domain_remove`'s known
    // race.
    domain_admin: tokio::sync::Mutex<()>,
    // The fence a removal raises against new co-editing joins while it sweeps
    // the domain's rooms. Write-held by `Engine::unregister_domain`, read-held
    // by each collab join (`RestState::join_pass` delegates here), so a join
    // and a removal of the same domain cannot interleave.
    join_fence: tokio::sync::RwLock<()>,
    // The open co-editing rooms, so a removal can save and close the rooms of
    // the domain it is about to unregister. A `Weak`, because
    // `CollabSessions` holds an `Arc<Engine>` and a strong handle here would
    // be a cycle neither side ever drops; `None` (nothing installed) is every
    // engine that serves no web surface, which has no rooms to close.
    collab: std::sync::OnceLock<std::sync::Weak<crate::collab::session::CollabSessions>>,
    // The private-domain resolver every scoped read is filtered through.
    // Every serving stack installs it before it answers anything
    // (`client::install_domain_access`: the daemon with its HTTP surface on
    // or off, the embedded stdio stack and a one-shot tool run), because a
    // Reflection page reaches the readers of its domain whoever writes it;
    // `daemon::http_base` installs it too, for a router built on its own.
    //
    // A `OnceLock` rather than a field on the constructor because the engine
    // is built long before - and often without - an accounts database: the
    // other one-shot CLI commands and every test engine never install one,
    // and `Engine::hidden_domains` answers `None` for them, which is the same
    // answer the `Scope::Unrestricted` those surfaces pass would have
    // produced anyway. Set once and never replaced, so a second
    // router built over one engine keeps the first store rather than silently
    // swapping the authority mid-flight.
    domain_access: std::sync::OnceLock<Arc<crate::scope::DomainAccess>>,
    // Counts the people who use this server. Only the daemon installs it, and
    // only while the usage metrics are on.
    usage: std::sync::OnceLock<Arc<crystalline_identity::usage::Usage>>,
    // The accounts a rename moves records in when no resolver is installed:
    // on Postgres a standalone command hands the database's accounts here
    // before it finishes a rename an earlier run left half done, because the
    // accounts file in the state directory is never read there.
    rename_accounts: std::sync::OnceLock<Arc<crate::scope::DomainAccess>>,
    // Why the resolver above could not be built, on a stack that tried to
    // build one (every serving stack does, before it answers anything) and
    // could not open the accounts store. While it is set and no resolver is,
    // nobody knows who reads a domain, so a Reflection source outside its
    // page's domain is refused and the queue names every such source: the
    // check fails closed instead of letting everything through.
    domain_access_unavailable: std::sync::OnceLock<String>,
    // Where the accounts store would be, on a stack that found none when it
    // started: no account and so no private domain existed then. Should the
    // file appear while the stack runs, the readers are unknown again and
    // the check fails closed until a restart installs the resolver.
    domain_access_absent: std::sync::OnceLock<std::path::PathBuf>,
    // Who reads and writes the domains connected to GitHub through the
    // GitHub App: one governor and one cache per engine, built on the first
    // `Engine::knowledge_governor` and handed to every `DomainAccess` this
    // engine is served through (the engine's own and the JSON API's), so
    // they all answer from the same snapshots.
    github_governor: std::sync::OnceLock<Arc<GithubGovernor>>,
    // Whether a background load of the App slot is running
    // (`Engine::preload_github_app`), so a request never starts a second one.
    app_loading: Arc<std::sync::atomic::AtomicBool>,
    // The servers this machine offers domains from (`crystalline connect`),
    // installed once by whoever serves this engine to its owner: the daemon at
    // start, a one-shot CLI command before it routes. Absent everywhere else
    // (a served instance's HTTP surface, most tests), where nothing is
    // mounted and nothing is hidden.
    sources: std::sync::OnceLock<Arc<crystalline_remote::SourceSet>>,
    // The origin rule the HTTP surface was built with, installed once by
    // `http_base`. It answers what this instance is called, for a local caller
    // and an HTTP one alike; absent in every process that serves no HTTP
    // surface, which is the same set that never had one to disagree with.
    web_origin: std::sync::OnceLock<Arc<dyn crate::web_url::WebOrigin>>,
    // Who a login is to a reader of the backup branch, installed once by the
    // daemon when it has the accounts. Absent, a backup names every account
    // "Someone".
    display_names: std::sync::OnceLock<Arc<dyn DisplayNames>>,
    // Held for a read-change-write of the file that says who edited which
    // page since its last backup, never across an await.
    backup_editors: std::sync::Mutex<()>,
    // The lists and texts of old versions read from GitHub, for every reader.
    history: history::HistoryCache,
    // The sessions currently working inside somebody else's draft. Always
    // present rather than a `OnceLock` like the resolver above: it is a plain
    // in-memory registry with no store behind it, so an engine that nobody
    // ever joins anything through simply holds an empty one. See
    // [`crate::join`] for why a join belongs to a session and not to an
    // account.
    joins: Arc<crate::join::Joins>,
    // The domains a rename has paused and the writes running in each: a
    // write, sync or watcher pass into a paused domain waits or is skipped,
    // and a rename waits for the writes already running. See
    // [`crate::rename::RenamePause`] and `Engine::rename_domain_local`.
    rename_pause: crate::rename::RenamePause,
    // The one rename this engine runs at a time, as the local name it
    // renames, the name it gets and how it is finished if it stops; a second
    // one is refused while it is taken.
    rename_slot: std::sync::Mutex<Option<(String, String, String)>>,
    // Why the last adoption of a declared name failed, by the local name that
    // keeps waiting: set when the rename after a sync fails, cleared when it
    // lands or waits for a known reason. `crystalline doctor` reads it.
    adoption_failures: std::sync::Mutex<HashMap<String, String>>,
    // Held by `Engine::adopt_domain_names` from its plan to the end of its
    // renames, so two adoptions never plan the same rename.
    adoption_lock: tokio::sync::Mutex<()>,
    // The sessions already told about a domain's pending rename question, as
    // (session key, local domain name): the guidance line goes out once per
    // session and domain. In memory only, so a restart tells everyone again.
    rename_nudged: std::sync::Mutex<HashSet<(String, String)>>,
    // Set while a rename is between its index row step and its config step:
    // a spelling push then would drop the alias the index row step left for
    // the old name, since the configuration does not list it yet. A refresh
    // in that window only marks the table stale.
    names_frozen: std::sync::atomic::AtomicBool,
    // Whether this process holds the ownership of the state directory (the
    // lock a daemon holds for its whole life). True for every engine but the
    // one-shot standalone command's, which takes the lock only for the
    // moment it needs it: a rename journal is run, and a MANIFEST name
    // adopted, only while it is held, so no two processes do either at once.
    holds_state_dir: std::sync::atomic::AtomicBool,
    // This machine's own index, configuration and state directory, as a
    // plain command opens them, when the opener said so
    // ([`Engine::with_machine_owner`]). A rename and a name adoption move
    // this machine's state folders and configuration, so they run only when
    // the engine opened exactly these; with none set (an engine built by a
    // test) nothing is compared, and with a lookup that failed nothing runs.
    machine_owner: Option<crate::rename::MachineOwner>,
    // The rename test seams: a failure after one step, and a hold after one.
    #[cfg(any(test, feature = "testing"))]
    rename_fail_after: std::sync::Mutex<Option<crate::rename::RenameStep>>,
    // A failure of the rows of the next asset move, after its rename, and
    // what its undo meets.
    #[cfg(any(test, feature = "testing"))]
    asset_move_fault: std::sync::Mutex<Option<asset_home::AssetMoveFault>>,
    // A failure of the next reflection index write, inside its transaction.
    #[cfg(any(test, feature = "testing"))]
    reflection_index_fault: std::sync::atomic::AtomicBool,
    // And a hold on the next write right after it is counted.
    #[cfg(any(test, feature = "testing"))]
    write_hold: std::sync::Mutex<Option<Arc<crate::rename::RenameHold>>>,
    // And a hold on the next share-link join right before it is opened.
    #[cfg(any(test, feature = "testing"))]
    join_hold: std::sync::Mutex<Option<Arc<crate::rename::JoinHold>>>,
    // And a hold on the next adoption between its plan and its renames.
    #[cfg(any(test, feature = "testing"))]
    adoption_hold: std::sync::Mutex<Option<Arc<crate::rename::RenameHold>>>,
    // And a hold on the next take-in of a look at the config file.
    #[cfg(any(test, feature = "testing"))]
    take_in_hold: std::sync::Mutex<Option<Arc<crate::rename::RenameHold>>>,
    // And a hold on the next removal of a domain, after one of its steps.
    #[cfg(any(test, feature = "testing"))]
    removal_hold: std::sync::Mutex<Option<(RemovalStep, Arc<crate::rename::RenameHold>)>>,
    #[cfg(any(test, feature = "testing"))]
    rename_hold:
        std::sync::Mutex<Option<(crate::rename::RenameStep, Arc<crate::rename::RenameHold>)>>,
    // How long a rename waits for the writes running in a domain before it
    // gives up, when a test wants less than the real limit.
    #[cfg(any(test, feature = "testing"))]
    rename_drain_wait: std::sync::Mutex<Option<std::time::Duration>>,
    // The event-stream seam: while armed, `hidden_domains` and
    // `domain_screen` fail the way an
    // accounts store that cannot answer does. See
    // `Engine::fail_hidden_domains`.
    #[cfg(any(test, feature = "testing"))]
    fail_hidden_domains: std::sync::atomic::AtomicBool,
}

/// One drafted engram, as the share-link surface hands it to the account a
/// link was redeemed by.
///
/// Four fields and no more, because this is the whole of what crosses between
/// two actors' overlays: where the draft stands, what it answers to, what it
/// says, and the version token a save of it has to present. No neighbours, no
/// backlinks, no advisory - a granted draft is one page handed over by its
/// author, not a corner of the index opened up.
#[derive(Clone, Debug)]
pub struct GrantedDraft {
    /// The domain-relative path the draft stands at.
    pub path: String,
    /// The address it answers to, which is how a save of it is addressed.
    pub permalink: String,
    /// The markdown as its author last left it, frontmatter and all.
    pub content: String,
    /// The lowercase hex SHA-256 of `content`: the `expected_checksum` a save
    /// of this draft presents, and the `ETag` a reader of it holds.
    pub checksum: String,
}

/// One granted draft as a read payload: the shape [`Engine::read_engram`]
/// answers with, filled in for a page whose rows belong to somebody else.
///
/// Written out here rather than shared with the read path it mirrors, because
/// half of what that path does cannot be done for a granted draft and the
/// other half must not be. The inbound summary is absent (nothing points at a
/// draft), the outbound edges are all unresolved (a grant widens one path, not
/// a neighbourhood), and two keys are added that no other read carries:
/// `draft` and `draft_owner`, which are what keep a draft standing where the
/// team's page stands from being mistaken for it.
fn granted_draft_json(domain: &str, owner: &str, draft: &GrantedDraft) -> Result<Value> {
    // Handed back as LF, with the checksum of the row as it is held.
    let content = crystalline_core::to_lf(&draft.content);
    let engram = parse_engram(&content).map_err(|e| EngineError::Invalid(e.to_string()))?;
    // A relative link that lands under `assets/` names a file, as on the read
    // path.
    let edge = |target: &crystalline_core::LinkTarget| {
        target.form != crystalline_core::LinkForm::Relative
            || !crystalline_core::attachment::link_lands_in_assets(&draft.path, &target.target)
    };
    let relations: Vec<Value> = engram
        .relations
        .iter()
        .filter(|r| edge(&r.target))
        .map(|r| {
            json!({
                "line": r.line,
                "rel_type": r.rel_type,
                "target": r.target,
                "resolved": false,
            })
        })
        .collect();
    let links: Vec<Value> = engram
        .links
        .iter()
        .filter(|l| edge(&l.target))
        .map(|l| json!({ "line": l.line, "target": l.target, "resolved": false }))
        .collect();
    let title = if engram.frontmatter.title.is_empty() {
        draft.permalink.clone()
    } else {
        engram.frontmatter.title.clone()
    };
    Ok(json!({
        "domain": domain,
        "permalink": draft.permalink,
        "title": title,
        "type": engram.frontmatter.engram_type,
        "status": engram.frontmatter.status.clone().unwrap_or_default(),
        "path": draft.path,
        "url": format!("crystalline://{domain}/{}", draft.permalink),
        "content": content,
        "checksum": draft.checksum,
        "frontmatter": engram.frontmatter,
        "observations": engram.observations,
        "relations": relations,
        "links": links,
        "draft": true,
        "draft_owner": owner,
    }))
}

/// What a scoped read hands the store as its domain filter, once the caller's
/// own filter and the domains it may not see have been reconciled.
///
/// Three answers rather than an `Option<Vec<String>>`, because the empty vector
/// is ambiguous where it matters most: the store reads "no filter" as "every
/// domain", so a caller whose entire filter was hidden would be answered with a
/// sweep of everything. [`ScopedDomains::Nothing`] is that case, named.
#[derive(Debug, PartialEq)]
enum ScopedDomains {
    /// Nothing is hidden from this caller, so the query keeps the filter it was
    /// given - empty (every domain) or not. The machine owner's answer, and the
    /// answer on any installation where nobody made a domain private.
    AsAsked,
    /// Query exactly these domains.
    Only(Vec<String>),
    /// Nothing in range is readable by this caller. The answer is an empty
    /// result, which is what a domain nobody registered already produces.
    Nothing,
}

/// Mark one graph node as the reader's own draft, and say nothing at all about
/// a base row.
///
/// Emitted only when there is something to say, so a domain that takes changes
/// directly answers the JSON it always answered, key for key - which is what
/// the byte-identity test pins. A reader only ever meets their own drafts in a
/// slice, so the flag needs no owner beside it.
fn mark_draft(node_json: &mut Value, node: &GraphNode) {
    if node.actor.is_empty() {
        return;
    }
    if let Some(obj) = node_json.as_object_mut() {
        obj.insert("draft".to_string(), json!(true));
    }
}

/// Cut every node in a hidden domain out of a graph slice, and with it every
/// edge that had an end there.
///
/// A dangling edge is as much of a disclosure as the node it points at - it
/// says an engram exists, in a domain the caller was told nothing about - so
/// the two go together, and this runs before anything ranks or caps the slice.
/// A no-op when nothing is hidden, which is every unscoped read.
fn retain_visible(slice: &mut GraphSlice, hidden: &HashSet<String>) {
    if hidden.is_empty() {
        return;
    }
    slice.nodes.retain(|node| !hidden.contains(&node.domain));
    let kept: HashSet<i64> = slice.nodes.iter().map(|node| node.id.0).collect();
    slice
        .edges
        .retain(|edge| kept.contains(&edge.from.0) && kept.contains(&edge.to.0));
}

/// One identity's cached GitHub credential for one host: the resolved store
/// and the token it held at the single keychain read this process ever does for
/// that pair. The token is non-optional - only a present-token outcome is ever
/// cached, so an entry existing in [`Engine::github_tokens`] means a token
/// exists - and the type carries no `Debug` impl, so a cached secret cannot
/// reach a log line or panic message through the engine's own `Debug`.
struct CachedGithub {
    store: TokenStore,
    token: StoredToken,
}

/// Who a write verb acts as, resolved by each surface before it calls the
/// engine. Read verbs never carry one: pulls, polls and probes stay on the one
/// instance credential whatever `github.share_identity` says, so a person with
/// no GitHub connection of their own still sees everything the instance sees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareActor {
    /// The machine owner: the CLI, control-socket clients and stdio MCP.
    Owner,
    /// An authenticated account: Fluid, the REST API and an HTTP MCP session
    /// that authenticated at the door (`auth.mcp`), which acts as the account
    /// whose token opened it.
    Account(String),
    /// An agent over HTTP MCP on an instance that does not make agents
    /// authenticate, so the transport carries no user auth and there is nobody
    /// to be: resolved through the `github.agent_identity` setting.
    HttpAgent,
    /// A scheduled or headless reflect or evolve run with no account: the
    /// machine's own work, not a person's. With a usable GitHub App and no
    /// `github.share_identity` it goes through the App, so the bot authors it.
    /// Otherwise it is [`ShareActor::Owner`]. Only
    /// `Engine::automation_share` takes this actor: a person at the machine (the
    /// CLI, the control socket, stdio MCP) is a person.
    Machine,
    /// A run by an agent of the loops, by its unique name. It shares as
    /// [`ShareActor::Machine`] does: through the GitHub App when there is
    /// one and `github.share_identity` is `instance` or not set, with the
    /// instance credential when there is no App. An agent has no personal
    /// GitHub identity, so where `personal` is set by name its share is
    /// refused and the changes stay here. Unlike the machine it drafts under
    /// its own name on a domain that reviews changes, and its commits name it.
    Agent(String),
}

/// What a removal knows about how much knowledge is at stake.
///
/// The two absent cases are not the same fact, and keeping them apart is the
/// whole point of the type: a domain the index holds no row for has synced
/// nothing, while a count that could not be read is a number that exists and is
/// unavailable. Collapsing them into one `None` is how a purge gate fails open,
/// and it is what leaves the removal question quietly missing the figure it
/// promises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemovalCount {
    /// The index answered: this many engrams.
    Known(i64),
    /// The index answered and holds no row for this domain.
    Absent,
    /// The index could not be read. For a virtual domain this only reaches a
    /// caller that already set `purge`; without it the unknown count is a
    /// refusal.
    Unreadable,
}

impl RemovalCount {
    /// The count as a preview reports it: the number, or null for either
    /// absent case. `engrams_unknown` beside it is what tells them apart.
    fn as_json(self) -> Value {
        match self {
            RemovalCount::Known(n) => Value::from(n),
            RemovalCount::Absent | RemovalCount::Unreadable => Value::Null,
        }
    }

    /// Whether the count is absent because the index could not be read.
    fn is_unreadable(self) -> bool {
        matches!(self, RemovalCount::Unreadable)
    }
}

/// Which credential a SHARE PREVIEW may compute on when the acting identity has
/// no personal one of its own. A preview writes nothing to the forge - it pulls,
/// detects local changes and names the layer a share would target - so the two
/// answers differ only in what a caller wants a missing connection to mean.
///
/// This is a preview-only choice. The share itself always resolves the acting
/// identity's own credential and refuses without it, in every mode and on every
/// surface, which is what makes serving the plan a read rather than a loophole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewCredential {
    /// The share's own, or the share's own refusal: the answer the share
    /// itself would give, so a preview never promises a share this instance
    /// would then refuse (the preview's write-class refusal probes ride
    /// along). No surface asks before a share with it any more; the engine's
    /// tests use it, and it stays for a caller that wants the exact answer.
    ActingIdentity,
    /// The instance credential where the acting identity holds no personal
    /// token: the read-scope plan of spec section 6, which is what lets a
    /// browser show what a share would carry BEFORE the person connects. A
    /// personal token is a read superset of the instance one - any collaborator
    /// reads what the instance reads - so nothing here is served that the
    /// connected answer would have hidden, and nothing is written either way.
    ReadScopeFallback,
}

pub use crate::rename::RenameStep;
#[cfg(any(test, feature = "testing"))]
pub use crate::rename::{JoinHold, RenameHold};
pub use crate::scope::OWNER_IDENTITY_NAME;
pub use crystalline_core::provision::{
    ArtifactListing, ArtifactListingReport, SelectionChange, SelectionOutcome,
};
pub use crystalline_core::threads::ThreadTarget;
pub use disclosure::{DISCLOSURE_CHANGED, DisclosureAsk, NOBODY_ASKED_NOTE, REPO_READERS_UNKNOWN};
pub use domain_settings::{DOMAIN_SETTINGS_HOW, PolicyEdit, VIRTUAL_NO_RULES};
#[cfg(any(test, feature = "testing"))]
pub use names::SpellingPushFault;
pub use write_block::WriteBlock;

/// What a write is told when it reaches a domain that reviews changes before
/// they land and nobody can say whose draft it would join.
///
/// A draft belongs to an actor. With no identity there is no actor, so there
/// is nothing to write into - and the one thing that must never happen instead
/// is the write falling through onto the folder the team reviewed. So the verb
/// refuses, and the refusal teaches the way in rather than stating a rule: an
/// agent that reads it can act on it in one step.
pub const OVERLAY_NEEDS_IDENTITY: &str = "this domain reviews changes before they land, so a write needs to know whose draft it joins - connect with your MCP token (issued in Fluid under profile > Agent access) and try again";

/// What somebody who can SEE another person's draft is told when they try to
/// write into it without having joined it.
///
/// A share-link and a join are two different things on purpose: being handed a
/// draft to read is not agreeing to type into somebody else's work, and an
/// agent holding its account's links has not been told to edit anything. So
/// this refusal is not a wall, it is a fork, and it names both ways through -
/// join the draft and the writing lands in its author's overlay where they
/// will see it, or write your own and it lands in yours, where it always did.
/// What somebody working inside a shared draft is told when they reach for a
/// file that draft does not carry.
///
/// A fork rather than a wall, like [`granted_needs_join`] beside it, and it
/// names the file: the two ways forward are asking the person whose work it is,
/// which is the only way somebody else's staged file should ever change, and
/// drafting one's own copy, which needs nobody's permission.
pub fn joined_files_are_the_drafts(owner: &str, draft: &str, path: &str) -> String {
    format!(
        "this session is working inside {owner}'s draft of '{draft}', and a join carries that \
         page and the files it points at - '{path}' is neither. It is somebody else's work: ask \
         its author to change it, or draft your own copy in your own overlay."
    )
}

/// What a write inside somebody's draft is told when it would land somewhere
/// else.
///
/// One sentence for the two surfaces that can be inside a draft - a request
/// carrying a join, and a co-editing room over an overlay document - because
/// it is one rule: you are inside ONE page, and a write that resolved to
/// another page is not that page's. A room reaches it when the document's own
/// frontmatter starts claiming to be a different engram, which is the way an
/// address moves without anybody saying so.
pub fn joined_write_is_elsewhere(owner: &str, draft: &str, path: &str) -> String {
    format!(
        "this session is working inside {owner}'s draft of '{draft}', so a write to '{path}' has \
         nowhere to land: leave that draft first, and the write goes back to being your own"
    )
}

pub fn granted_needs_join(owner: &str, permalink: &str) -> String {
    format!(
        "'{permalink}' is {owner}'s draft, shared with you to read: writing into it is a second step. \
         Join the draft and your changes land in {owner}'s copy, where {owner} reviews them; or \
         draft your own copy in your own overlay and leave theirs as it stands."
    )
}

/// How a granted draft answers an identifier. Ordered: a permalink match
/// beats a title match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum GrantMatch {
    Permalink,
    Title,
}

/// Whether `draft` answers `identifier` (a `crystalline://` URL already
/// reduced to its permalink): by its permalink, exactly, or by its title,
/// lowercased on both sides the way the resolver's title step compares. A
/// path or a path stem answers nothing, for a granted draft as for every
/// other engram.
pub(crate) fn grant_match(draft: &GrantedDraft, identifier: &str) -> Option<GrantMatch> {
    if draft.permalink == identifier {
        return Some(GrantMatch::Permalink);
    }
    let title = parse_engram(&draft.content).ok()?.frontmatter.title;
    (!title.is_empty() && title.to_lowercase() == identifier.to_lowercase())
        .then_some(GrantMatch::Title)
}

/// What somebody inside a join is told when the draft they joined is no longer
/// there - its author renamed it, folded it, or took it back.
///
/// Without this the refusal for a write at any other path names the draft they
/// joined, which is a sentence about a page that has moved and no way to tell
/// that from a mistyped address.
pub fn joined_draft_is_gone(owner: &str, draft: &str) -> String {
    format!(
        "the draft you joined - {owner}'s '{draft}' - is not there any more: it was renamed, \
         folded into the domain, or taken back. Leave it, and ask {owner} for a fresh link if \
         there is still work to do together."
    )
}

/// What a share hears when its OWN proposal is already open in a domain that
/// reviews changes.
///
/// The next share would stack a layer on that one, which review mode cannot
/// serve (`Engine::refuse_open_proposal_while_reviewing` gives the two
/// reasons), so the way through is to withdraw what is open and share again -
/// which this actor may do, because the proposal is theirs.
pub const REVIEW_NO_STACKING: &str = "this domain reviews changes; stacking on an open layer is not supported while it does - withdraw it and share again";

/// What a share hears when SOMEBODY ELSE's proposal is open in a domain that
/// reviews changes: whose it is and what to do.
///
/// A separate answer from [`REVIEW_NO_STACKING`] because the way forward is
/// different in kind. This actor cannot withdraw a proposal that is not theirs,
/// so telling them to would be telling them to do something they may not do,
/// and telling them to share a fresh proposal would be telling them to do the
/// very thing being refused. A proposal with no owner on record may be the
/// asker's own, so its sentence is true for everyone and names withdrawing it
/// as the way out for its opener.
pub(crate) fn review_proposal_is_anothers(owner: Option<&str>, number: u64) -> String {
    match owner {
        Some(owner) => format!(
            "{owner}'s proposal #{number} is still open. Share again when it is merged or closed."
        ),
        None => format!(
            "Proposal #{number} is still open, and Crystalline does not know who opened it. Share \
             again when it is merged or closed, or withdraw it if it is yours."
        ),
    }
}

/// The refusal a write verb answers with in personal mode when the acting
/// identity has connected no GitHub account of its own (spec section 6, and the
/// locked decision behind it: no silent fallback to the instance token, ever).
/// Surface-neutral on purpose - it names both ways back - because the engine
/// serves Fluid, the REST API, MCP and the CLI from this one string; a surface
/// that can say something sharper says it in its own layer.
const PERSONAL_TOKEN_MISSING: &str = "This instance shares with personal GitHub identities. Connect yours in Fluid (profile > GitHub identity) or run 'crystalline connect github --personal', then share again.";

/// [`PERSONAL_TOKEN_MISSING`] on an instance with a GitHub App, where a
/// person links GitHub through the App instead of connecting a token: what a
/// `personal` share by an identity without an App user token is refused
/// with. The machine owner has no account to link and connects without
/// `--as`; its token alone is what its shares go out on.
const PERSONAL_LINK_MISSING: &str = "This instance shares with personal GitHub identities through its GitHub App. Link yours in Fluid (profile > GitHub identity) or run 'crystalline connect github --personal --as <account>' (without --as for this machine's owner), then share again.";

/// [`PERSONAL_TOKEN_MISSING`] for a person, who shares from a session and may
/// not be an admin: plain words and the fix, no command line.
const PERSON_TOKEN_MISSING: &str = "This instance shares with personal GitHub identities. Connect yours in your profile, under GitHub identity, then share again.";

/// [`PERSONAL_LINK_MISSING`] for a person: plain words and the fix, no command
/// line.
const PERSON_LINK_MISSING: &str = "This instance shares with personal GitHub identities. Link yours in your profile, under GitHub identity, then share again.";

/// The refusal an HTTP-MCP write gets when this instance shares personally and
/// no agent identity is configured. HTTP MCP carries no user auth, so there is
/// nobody to resolve a credential for until an admin names the account those
/// shares run as - which is what this message teaches, rather than reporting a
/// missing token for an identity the caller never chose.
/// The refusal a run by an agent of the loops gets where an admin set
/// `github.share_identity` to `personal` by name: an agent has no GitHub
/// identity of its own and never borrows the machine owner's. Plain words, for
/// whoever reads the run's report.
const AGENT_SHARES_NO_PERSONAL: &str = "This instance shares with personal GitHub identities, and an agent has none of its own, so this run kept its changes here. Ask an admin to share with the instance identity or through a GitHub App.";

const AGENT_IDENTITY_UNSET: &str = "This instance shares with personal GitHub identities and no agent identity is configured. Ask an admin to name the account agents share as, or share from Fluid or the CLI.";

/// The [`TokenIdentity`] one account's personal credential lives under, or the
/// teaching refusal for a name that cannot address a credential at all.
///
/// The auth store allows any non-whitespace name, while a credential is
/// addressed by a strict `[a-z0-9._-]` allowlist
/// ([`crystalline_remote::valid_identity_name`], which is what stops a name
/// from choosing where a token file lands). The gap is small and real, so it is
/// caught HERE - when someone connects an identity - and said in words that
/// name the fix, rather than months later as the token store's generic refusal
/// on that person's first share.
///
/// The rejected name is quoted back through `escape_debug`: it failed the
/// allowlist, so unlike everywhere else this crate interpolates an identity
/// name, it may carry a control byte or a terminal escape, and this message is
/// rendered in a browser, a terminal and a log line alike. A name that is
/// merely outside the allowlist (`ann+lee`) prints exactly as it was typed.
fn personal_identity(account: &str) -> Result<TokenIdentity> {
    if !crystalline_remote::valid_identity_name(account) {
        return Err(EngineError::Invalid(format!(
            "your account name '{}' cannot hold a GitHub identity - account names for sharing use lowercase letters, digits, dots, hyphens and underscores; ask an admin to recreate the account",
            account.escape_debug()
        )));
    }
    Ok(TokenIdentity::Personal(account.to_string()))
}

/// How long a status read remembers that a personal token was not there.
const TOKEN_MISSING_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// The [`Engine::github_tokens`] cache key for one credential on one host.
///
/// A unit separator joins the parts because an identity name can never contain
/// one: [`crystalline_remote::valid_identity_name`] is an allowlist of
/// `[a-z0-9._-]`, so no name can impersonate another identity or swallow the
/// host boundary. The instance credential keeps a slot of its own, which is
/// what stops a personal write from ever being served the machine's token out
/// of the cache.
fn credential_cache_key(identity: &TokenIdentity, host: Option<&str>) -> String {
    let host = host.unwrap_or("");
    match identity {
        TokenIdentity::Instance => format!("i\u{1f}{host}"),
        TokenIdentity::Personal(name) => format!("p\u{1f}{name}\u{1f}{host}"),
    }
}

/// Whether a refusal is the one a share preview may compute past: personal mode
/// with no credential on file for the acting identity.
///
/// Matched on the frozen text rather than on a variant of its own, because that
/// text IS the distinguishing fact - [`PERSONAL_TOKEN_MISSING`] is produced at
/// exactly one place ([`Engine::resolve_share_credential_in`]), its App
/// counterpart [`PERSONAL_LINK_MISSING`] only where an App user token is
/// missing or gone (`Engine::personal_user_token`), and every other
/// refusal a preview can meet (an unset agent identity, a name no credential can
/// be addressed under, no instance connection at all, an unreadable store) has
/// to keep standing for both kinds of caller.
fn is_personal_token_missing(e: &EngineError) -> bool {
    matches!(e, EngineError::Remote(RemoteError::Refused(text))
        if [
            PERSONAL_TOKEN_MISSING,
            PERSONAL_LINK_MISSING,
            PERSON_TOKEN_MISSING,
            PERSON_LINK_MISSING,
        ]
        .contains(&text.as_str()))
}

/// Turns a write failure on a PERSONAL credential into the teaching error that
/// failure actually needs (spec section 8). `login` is `None` for an
/// instance-credential write, which keeps today's texts untouched.
///
/// Two failures are personal mode's own, and both are unreadable in their raw
/// form: a 403 means the account authenticated fine and simply cannot push to
/// this repository (stacks are same-repo and forks are unsupported, so
/// collaborator access is a hard requirement, not a suggestion), and an expired
/// token means THIS person's connection lapsed, not the instance's - so the
/// instruction is to reconnect their own identity rather than to run the
/// machine-wide connect. Every other error passes through: an offline machine
/// or a rate limit is the same event whoever was acting.
///
/// The collaborator rewrite is keyed to an `Api { status: 403 }` whose
/// message is a permission refusal ([`is_permission_refusal`]). Any other
/// 403 (an archived repository, a ruleset, a secondary rate limit) says
/// what GitHub said, with the repository ([`refused_write`]): adding a
/// collaborator would not clear it. An organization-policy refusal
/// ([`RemoteError::SsoAuthorizationRequired`],
/// [`RemoteError::OauthAppRestricted`]) is also a 403 upstream, but the
/// provider has already turned it into the accurate instruction, and adding
/// a collaborator would not clear either of them.
fn enrich_write_error(e: RemoteError, login: Option<&str>, repo: &str) -> RemoteError {
    let Some(login) = login else {
        return e;
    };
    match e {
        RemoteError::Api {
            status: 403,
            message,
            ..
        } if !is_permission_refusal(&message) => refused_write(repo, &message),
        RemoteError::Api { status: 403, .. } => RemoteError::Refused(format!(
            "your GitHub account @{login} needs write access to {repo} - ask a maintainer to add you as a collaborator."
        )),
        RemoteError::AuthExpired { .. } => RemoteError::Refused(format!(
            "the GitHub connection for @{login} has expired or was revoked - reconnect your GitHub identity in your profile, or from the command line if you share from there."
        )),
        other => other,
    }
}

/// [`enrich_write_error`] for a share, plus the one failure a share on the
/// instance credential reads badly raw: GitHub refusing the blob or the
/// commit with a permission 403 ([`is_permission_refusal`]) means the
/// account cannot write the repository at all, so neither a direct commit
/// nor a proposal can be made. Any other 403 says what GitHub said
/// ([`refused_write`]). The two
/// organization-policy refusals are their own variants by now and pass
/// unchanged, and personal mode keeps the words `enrich_write_error` gives it.
fn share_write_error(e: RemoteError, login: Option<&str>, repo: &str) -> RemoteError {
    match (e, login) {
        (
            RemoteError::Api {
                status: 403,
                message,
                ..
            },
            None,
        ) => {
            if is_permission_refusal(&message) {
                RemoteError::Refused(crystalline_remote::error::no_write_access_guidance(repo))
            } else {
                refused_write(repo, &message)
            }
        }
        (e, login) => enrich_write_error(e, login, repo),
    }
}

/// Whether GitHub's message for a 403 says the account may not write:
/// "Resource not accessible", "Must have push access" or
/// "Permission to ... denied", in any case.
fn is_permission_refusal(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("resource not accessible")
        || message.contains("must have push access")
        || (message.contains("permission to") && message.contains("denied"))
}

/// A write GitHub refused for a reason other than a missing permission,
/// with GitHub's own message.
fn refused_write(repo: &str, message: &str) -> RemoteError {
    RemoteError::Refused(format!("GitHub refused the write to {repo}: {message}"))
}

/// The engine's observable activity: what is running now and what finished
/// last. Fed exclusively through [`ActivityGuard`]s.
#[derive(Default)]
pub(crate) struct ActivityState {
    next_token: u64,
    current: Vec<(u64, ActivityEntry)>,
    last_done: Option<(ActivityEntry, Stamp)>,
}

#[derive(Clone)]
pub(crate) struct ActivityEntry {
    kind: &'static str,
    domain: Option<String>,
    started_at: Stamp,
}

impl ActivityState {
    /// Register an operation and hand back the guard that ends it.
    pub(crate) fn begin(
        state: &Arc<std::sync::Mutex<ActivityState>>,
        kind: &'static str,
        domain: Option<&str>,
    ) -> ActivityGuard {
        let mut inner = state.lock().unwrap();
        inner.next_token += 1;
        let token = inner.next_token;
        inner.current.push((
            token,
            ActivityEntry {
                kind,
                domain: domain.map(str::to_string),
                started_at: time::now(),
            },
        ));
        ActivityGuard {
            state: Arc::clone(state),
            token,
        }
    }

    /// The status-report shape: `now` lists running operations with their
    /// elapsed seconds, `last` the most recently finished one.
    pub(crate) fn snapshot_json(&self) -> Value {
        let now = time::now();
        let current: Vec<Value> = self
            .current
            .iter()
            .map(|(_, e)| {
                json!({
                    "kind": e.kind,
                    "domain": e.domain,
                    "for_secs": (now - e.started_at).num_seconds().max(0),
                })
            })
            .collect();
        let last = self.last_done.as_ref().map(|(e, at)| {
            json!({
                "kind": e.kind,
                "domain": e.domain,
                "finished_at": at.rfc3339(),
            })
        });
        json!({ "now": current, "last": last })
    }
}

/// Ends the activity it belongs to on drop, recording it as the last
/// finished operation.
pub(crate) struct ActivityGuard {
    state: Arc<std::sync::Mutex<ActivityState>>,
    token: u64,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        if let Some(pos) = state.current.iter().position(|(t, _)| *t == self.token) {
            let (_, entry) = state.current.remove(pos);
            state.last_done = Some((entry, time::now()));
        }
    }
}

/// The single-flight state of the engine's embedding pass.
///
/// `running` says a pass is walking the backlog; `again` says a request
/// arrived while it was. Two passes over one backlog do not share it - each
/// keeps its own cursor, so the second re-embeds whatever the first has in
/// flight, splitting the CPU and doubling the in-flight pages for no extra
/// coverage. One pass at a time is therefore an engine invariant rather than a
/// call-site convention, and it holds for callers with no worker wired too.
///
/// Both flips happen under the one mutex, which is what keeps the invariant
/// from costing work: a caller either finds the pass running and hands it
/// `again`, or finds it finished and claims the next pass itself. There is no
/// instant where a request is neither served by the running pass nor able to
/// start its own.
#[derive(Default)]
pub(crate) struct EmbedGate {
    running: bool,
    again: bool,
}

/// What a request for an embedding pass did.
///
/// The two are worth telling apart wherever a caller reports the result to a
/// person: a turned-away request is work in progress, not an empty backlog, and
/// rendering it as "0 chunks embedded" is the silently-successful answer this
/// whole area has been fixing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedOutcome {
    /// This call walked the backlog and embedded that many chunks, then, when
    /// the walk left the active model covering every chunk, cleared that many
    /// chunks of another model's vectors.
    Embedded { chunks: usize, pruned: usize },
    /// A pass was already walking the backlog, so this request was folded into
    /// it: that pass walks the backlog again and covers whatever this caller
    /// had just written. Nothing was dropped and nothing needs re-asking.
    AlreadyRunning,
    /// Background embedding is paused because the provider failed as `kind`:
    /// either the pause held this pass back (`chunks` is `0`), or a batch of
    /// this pass failed and ended it after `chunks` chunks. The next pass may
    /// start in `retry_in`; the embed worker starts it then by itself.
    Paused {
        chunks: usize,
        retry_in: std::time::Duration,
        kind: crystalline_index::EmbedErrorKind,
    },
}

impl EmbedOutcome {
    /// The count for a caller that only wants a number, a turned-away request
    /// reading as zero.
    pub fn embedded(self) -> usize {
        match self {
            EmbedOutcome::Embedded { chunks, .. } | EmbedOutcome::Paused { chunks, .. } => chunks,
            EmbedOutcome::AlreadyRunning => 0,
        }
    }
}

/// Holds the claim on the embedding pass, releasing it on drop so a store
/// error, a panic or a dropped future cannot strand it.
pub(crate) struct EmbedPass {
    gate: Arc<std::sync::Mutex<EmbedGate>>,
    released: bool,
}

impl EmbedPass {
    /// Claim the pass, or `None` when one is already running - in which case
    /// the running pass is told to walk the backlog once more, so the caller's
    /// work is served by that walk instead of being dropped.
    fn claim(gate: &Arc<std::sync::Mutex<EmbedGate>>) -> Option<EmbedPass> {
        let mut state = gate.lock().unwrap();
        if state.running {
            state.again = true;
            return None;
        }
        state.running = true;
        // A walk starts at the head of the backlog, so it already covers
        // whatever an earlier request was asking for.
        state.again = false;
        drop(state);
        Some(EmbedPass {
            gate: Arc::clone(gate),
            released: false,
        })
    }

    /// Called once per walk: `true` to walk again because a request arrived
    /// during the one just finished, `false` to end the pass - which releases
    /// the claim there and then, in the same critical section a fresh caller
    /// checks.
    fn walk_again(&mut self) -> bool {
        let mut state = self.gate.lock().unwrap();
        if state.again {
            state.again = false;
            true
        } else {
            state.running = false;
            self.released = true;
            false
        }
    }
}

impl Drop for EmbedPass {
    fn drop(&mut self) {
        if !self.released {
            self.gate.lock().unwrap().running = false;
        }
    }
}

/// The single-flight state of the contradiction pass, the shape of
/// [`EmbedGate`] for the same reason: two passes over one pending set would
/// score the same pairs twice.
#[derive(Default)]
pub(crate) struct ContradictionGate {
    running: bool,
    again: bool,
}

/// Holds the claim on the contradiction pass, releasing it on drop.
pub(crate) struct ContradictionPass {
    gate: Arc<std::sync::Mutex<ContradictionGate>>,
    released: bool,
}

impl ContradictionPass {
    /// Claim the pass, or `None` when one is already running, which is then
    /// told to walk once more.
    fn claim(gate: &Arc<std::sync::Mutex<ContradictionGate>>) -> Option<ContradictionPass> {
        let mut state = gate.lock().unwrap();
        if state.running {
            state.again = true;
            return None;
        }
        state.running = true;
        state.again = false;
        drop(state);
        Some(ContradictionPass {
            gate: Arc::clone(gate),
            released: false,
        })
    }

    /// `true` to walk again because a request arrived during the walk just
    /// finished; `false` ends the pass and releases the claim.
    fn walk_again(&mut self) -> bool {
        let mut state = self.gate.lock().unwrap();
        if state.again {
            state.again = false;
            true
        } else {
            state.running = false;
            self.released = true;
            false
        }
    }
}

impl Drop for ContradictionPass {
    fn drop(&mut self) {
        if !self.released {
            self.gate.lock().unwrap().running = false;
        }
    }
}

/// What a request for a contradiction pass did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContradictionOutcome {
    /// `evolve.contradictions` is off: nothing was read, loaded or scored.
    Off,
    /// A pass was already running; it walks once more for this request.
    AlreadyRunning,
    /// Pairs were pending and the model could not be loaded. Logged once and
    /// reported by status; the load is tried again only once the setting is
    /// set again or the daemon starts again.
    ModelUnavailable,
    /// The embedding model has no measured line-similarity floor, so `V302`
    /// does not run: nothing is embedded, loaded or scored, and status and
    /// doctor say why.
    NoLineFloor,
    /// This call scored `pairs` engram pairs over `line_pairs` line pairs and
    /// left `remaining` pending for the next pass.
    Scored {
        pairs: usize,
        line_pairs: usize,
        remaining: usize,
    },
}

/// How long the loaded NLI model may sit unused before the tick drops it.
pub const NLI_IDLE_DROP: std::time::Duration = std::time::Duration::from_secs(600);

/// The first wait before a contradiction model whose download failed is
/// tried again. Each further failure doubles it, up to
/// [`NLI_FETCH_RETRY_MAX`].
pub const NLI_FETCH_RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(300);

/// The longest wait between two tries of a contradiction model download.
pub const NLI_FETCH_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(3600);

/// Builds the scorer for a model. The daemon's is
/// [`crystalline_index::nli::load_scorer`]; a test hands in a stub.
pub type ScorerLoader = Arc<
    dyn Fn(
            &'static crystalline_index::nli::NliModel,
        ) -> futures::future::BoxFuture<
            'static,
            crystalline_index::Result<Arc<dyn crystalline_index::nli::ContradictionScorer>>,
        > + Send
        + Sync,
>;

/// What a walk that left a domain with nothing pending saw of it, so the next
/// walk can skip the domain without parsing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SettledDomain {
    /// The digest of the NLI model, the related line, the embedding model and
    /// every path with its checksum.
    pub(crate) digest: String,
    /// The active model's embedded-chunk count at that walk, kept only when a
    /// possible candidate (current, with observations) had no lead vector
    /// yet: then a later embedding can add a pair without moving a stamp, so
    /// a moved count walks the domain again. `None` when every possible
    /// candidate had its vector, where only a stamp can change the pairs.
    pub(crate) coverage: Option<usize>,
    /// Whether the domain settled with pairs a failed batch left: a walk the
    /// tick marked as a retry walks it again, any other walk skips it.
    pub(crate) failing: bool,
    /// The row hashes of the domain's eligible observation lines at that
    /// walk. The digest pins the files, so they are still the lines in use
    /// while the domain is skipped, and a walk that skips it can still prune
    /// the line vectors no domain uses. Shared, so a skip copies no set.
    pub(crate) line_hashes: Arc<HashSet<String>>,
}

/// What a walk counted for one domain it parsed, kept for the sweep. The
/// digest and coverage are the walk's own, so the sweep can tell whether the
/// domain still looks the way it did when it was counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DomainCount {
    /// The walk digest at that walk (see [`SettledDomain::digest`]).
    pub(crate) digest: String,
    /// The embedded-chunk count, kept only when an engram that could take
    /// part had no lead vector yet (see [`SettledDomain::coverage`]).
    pub(crate) coverage: Option<usize>,
    /// Related pairs left unscored after that walk, known failures included.
    pub(crate) pending: usize,
    /// More related pairs cleared the line than the per-domain cap.
    pub(crate) capped: bool,
    /// The lead vectors met when the scope was over the vector cap.
    pub(crate) vectors_capped: Option<usize>,
    /// Current engrams with observations and no lead vector yet.
    pub(crate) unembedded: usize,
    /// Distinct observation lines of engrams that can take part.
    pub(crate) lines_eligible: usize,
    /// How many of those carry a vector for the embedding model.
    pub(crate) lines_embedded: usize,
}

/// One engram pair the scorer or the store failed on, at the checksums and
/// under the model it failed with. A pair that fails the same way twice is
/// not worth a walk on every write: it is retried once per tick at most, and
/// an edit that moves a checksum makes it a new pair.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FailedPair {
    pub(crate) repo: &'static str,
    pub(crate) a: i64,
    pub(crate) b: i64,
    pub(crate) checksum_a: String,
    pub(crate) checksum_b: String,
}

/// What the contradiction pass remembers between walks.
#[derive(Default)]
pub(crate) struct ContradictionState {
    /// Bumped by every change of `evolve.contradictions` (and by off). A walk
    /// publishes what it found only when the generation it started under is
    /// still current, so a walk under the old profile cannot overwrite the
    /// unknown pending a setting change just asked for.
    pub(crate) generation: u64,
    /// Related pairs left unscored per domain after the last walk, the pairs
    /// a failed batch left included. `None` until a walk has run, and again
    /// once the setting changes: unknown, which is what makes the tick ask.
    pub(crate) pending: Option<BTreeMap<String, usize>>,
    /// The date the last published walk read validity against. A new day
    /// asks for a walk with nothing written, since an engram can expire
    /// overnight.
    pub(crate) walked_on: Option<Day>,
    /// Per domain, the pairs the scorer or the store failed on. Skipped by
    /// every walk but a retry walk, which the tick asks for at most once per
    /// tick and only while the model is loaded anyway.
    pub(crate) failed: HashMap<String, HashSet<FailedPair>>,
    /// Set by the tick: the next walk retries the failed pairs once.
    pub(crate) retry_due: bool,
    /// Per domain, what the last walk that left it at zero saw, so a walk
    /// skips a domain nothing changed in.
    pub(crate) settled: HashMap<String, SettledDomain>,
    /// Per domain, what the last walk that parsed it counted, which is what
    /// the sweep's `V302` truncation lines read instead of walking the
    /// candidates again. Read only while its digest and coverage still
    /// match: a stale record is "not counted", never a quiet domain.
    pub(crate) counted: HashMap<String, DomainCount>,
    /// Why the model could not be loaded or a batch could not be scored.
    /// A load failure stays until the setting is set again; a batch failure
    /// until the next walk that loads nothing new and fails nothing.
    pub(crate) last_error: Option<String>,
    /// Whether that failure has been logged, so it is logged once.
    pub(crate) error_logged: bool,
    /// The model repo whose load failed. The loader wipes the checkpoint and
    /// downloads it again on a build error, so after a build error the pass
    /// never asks for that model again by itself: only a set
    /// `evolve.contradictions`, another profile or a daemon start does. A
    /// failed download is different, see `load_retry_at`.
    pub(crate) load_failed: Option<&'static str>,
    /// When a load that failed to download may be tried again: the tick asks
    /// for a pass once this has passed. `None` after a build error, which is
    /// never retried by itself.
    pub(crate) load_retry_at: Option<tokio::time::Instant>,
    /// The wait that set `load_retry_at`: [`NLI_FETCH_RETRY_FIRST`], doubled
    /// by every further download failure up to [`NLI_FETCH_RETRY_MAX`], and
    /// forgotten by a setting change or a load that succeeds.
    pub(crate) load_backoff: Option<std::time::Duration>,
    /// The shared virtual domains the last walk left to another instance,
    /// whose work claim it found held. Their pending does not make the tick
    /// ask for a pass; the tick checks their claims instead
    /// ([`Engine::recheck_contradiction_claims`]) and asks once one is free.
    pub(crate) waiting: BTreeMap<String, DomainId>,
}

/// The loaded scorer and when it last scored.
pub(crate) struct LoadedScorer {
    pub(crate) repo: &'static str,
    pub(crate) scorer: Arc<dyn crystalline_index::nli::ContradictionScorer>,
    pub(crate) last_used: tokio::time::Instant,
}

fn default_scorer_loader() -> ScorerLoader {
    Arc::new(
        |model: &'static crystalline_index::nli::NliModel| -> futures::future::BoxFuture<
            'static,
            crystalline_index::Result<Arc<dyn crystalline_index::nli::ContradictionScorer>>,
        > {
            if let Some(hold) = held_nli_load() {
                return Box::pin(hold_the_load(hold));
            }
            Box::pin(crystalline_index::nli::load_scorer(model))
        },
    )
}

/// How long the daemon's NLI loader holds a load, from
/// [`crate::overlay::NLI_LOAD_HOLD_ENV`], or `None`. A test-only seam in the
/// same spirit as the daemon's parked blocking task: the shutdown test needs
/// a load that is still running on a blocking thread when the daemon is asked
/// to stop, and a real download is neither hermetic nor slow on demand. An
/// unset, empty, zero or unparsable value holds nothing.
fn held_nli_load() -> Option<std::time::Duration> {
    std::env::var(crate::overlay::NLI_LOAD_HOLD_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(std::time::Duration::from_secs)
}

/// The held load: a blocking thread asleep for `hold`, then a failure, so it
/// never downloads anything.
async fn hold_the_load(
    hold: std::time::Duration,
) -> crystalline_index::Result<Arc<dyn crystalline_index::nli::ContradictionScorer>> {
    // Said out loud, so the test that sets it can tell the load is held.
    tracing::info!(
        "test hook: holding the contradiction model load for {}s",
        hold.as_secs()
    );
    let _ = tokio::task::spawn_blocking(move || std::thread::sleep(hold)).await;
    Err(IndexError::Nli(
        "test hook: the held contradiction model load ended".to_string(),
    ))
}

/// The reader an engine over `store` uses: the store's own read connections
/// when it has some, else [`LockedReader`] over the writer. The store was
/// just opened, so nothing holds its lock; a lock held anyway reads through
/// the writer.
fn reader_for(store: &Arc<StoreLock<dyn Store>>) -> Arc<dyn ReadStore> {
    if let Ok(guard) = store.try_lock()
        && let Some(pool) = guard.read_pool()
    {
        return pool;
    }
    Arc::new(LockedReader::new(store.clone()))
}

impl Engine {
    /// Build an engine around an already-open store, an optional provider and a
    /// config. A `None` provider can be installed later with [`Engine::set_provider`].
    /// `config_path` is the `--config` override (if any) this engine started
    /// with, used to re-read the config file when a domain is not in the
    /// startup snapshot; pass `None` when the caller never re-reads (a
    /// one-shot standalone CLI command already sees a fresh config).
    pub fn new(
        store: Arc<StoreLock<dyn Store>>,
        config: GlobalConfig,
        provider: Option<Arc<dyn EmbeddingProvider>>,
        config_path: Option<PathBuf>,
    ) -> Engine {
        take_acceleration(&config);
        let model_id = configured_model_id(config.embeddings.as_ref());
        let provider_name = configured_provider(&config);
        let chunk_params = ChunkParams::for_model(model_id.clone());
        // No overlay yet: file and effective start identical, so an engine
        // built without `with_env_overlay` behaves exactly as before the split.
        let file_config = config.clone();
        let skills_serve = config.skills_serve();
        let reader = reader_for(&store);
        // Read while nothing holds the lock, so a gate that only needs it
        // never queues for the writer; a lock held anyway asks on first use.
        let shared_database = std::sync::OnceLock::new();
        if let Ok(guard) = store.try_lock() {
            let _ = shared_database.set(guard.shares_database());
        }
        Engine {
            store,
            reader,
            config: std::sync::RwLock::new(config),
            file_config: std::sync::RwLock::new(file_config),
            overlay: EnvOverlay::default(),
            config_path,
            persisted: None,
            config_base: None,
            discovered_domains: std::sync::RwLock::new(HashMap::new()),
            freed_names: std::sync::Mutex::new(None),
            watch_tx: None,
            embed_tx: None,
            embed_gate: Arc::default(),
            embed_pace: Arc::default(),
            contradiction_tx: None,
            contradiction_gate: Arc::default(),
            contradiction_state: std::sync::Mutex::default(),
            scorer: std::sync::Mutex::new(None),
            scorer_loader: default_scorer_loader(),
            contradiction_data_cleared: std::sync::atomic::AtomicBool::new(false),
            file_hosting_known: std::sync::atomic::AtomicBool::new(false),
            line_vectors_model_pruned: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            contradiction_fact_walks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            contradiction_fact_loads: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            recorded_path_loads: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            reflection_text_loads: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            due_detections: std::sync::atomic::AtomicU64::new(0),
            sweep_gate: sweep_gate::SweepGate::default(),
            #[cfg(any(test, feature = "testing"))]
            page_text_reads: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            visibility_folds: std::sync::atomic::AtomicU64::new(0),
            reflection_generations: std::sync::Mutex::default(),
            pending_cache: std::sync::Mutex::default(),
            contradiction_facts_cache: std::sync::Mutex::default(),
            #[cfg(any(test, feature = "testing"))]
            contradiction_walks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            contradiction_today_override: std::sync::Mutex::new(None),
            model_cache_pruned: std::sync::RwLock::new(Vec::new()),
            provider: std::sync::RwLock::new(
                provider.map(|provider| MeasuredProvider::around(provider, &provider_name)),
            ),
            provider_name,
            model_id,
            chunk_params,
            read_only: false,
            auth_mcp_pinned: None,
            #[cfg(any(test, feature = "testing"))]
            prune_statements: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            detection_walks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            fail_next_source_edit: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            fail_next_disclosures: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            fail_next_start_restore: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            fail_next_convergence: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            hold_next_convergence_drop: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            hold_convergence_drop_skip: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            fail_next_merge_start: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            fail_next_half_settle: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            fold_hooks: std::sync::Mutex::new(Vec::new()),
            #[cfg(any(test, feature = "testing"))]
            file_settle_hook: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            refuse_next_personal_credential: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            fail_next_rename_scan: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            lose_next_relink_swap: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            hold_next_draft_edit: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            hold_next_discard: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            automation_now: std::sync::Mutex::new(None),
            automation_deliveries: std::sync::Mutex::new(HashMap::new()),
            agent_takes: automation::AgentTakes::default(),
            #[cfg(any(test, feature = "testing"))]
            hold_next_room_screen: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            hold_next_apply: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            hold_next_reparse: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            hold_next_proposal_record: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            hold_next_live_compose: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            hold_next_row_fence: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            hold_next_skill_check: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            hold_next_manager_admission: std::sync::Mutex::new(None),
            skills_serve,
            instance_id: String::new(),
            label: String::new(),
            resolved_label: std::sync::Mutex::new(None),
            hosted: std::sync::RwLock::new(HashMap::new()),
            shared_database,
            one_shot: false,
            taken: std::sync::Mutex::new(HashSet::new()),
            leases: std::sync::Mutex::new(HashMap::new()),
            heartbeat_secs: env_secs("CRYSTALLINE_HEARTBEAT_SECS", DEFAULT_HEARTBEAT_SECS),
            stale_secs: crystalline_index::stale_secs(),
            last_synced: std::sync::Mutex::new(HashMap::new()),
            index_memos: std::sync::Mutex::new(HashMap::new()),
            digest_memories: std::sync::Mutex::new(HashMap::new()),
            walk_counts: std::sync::Mutex::new(HashMap::new()),
            reparsing: std::sync::Mutex::new(HashSet::new()),
            reparse_waits: std::sync::Mutex::new(HashMap::new()),
            origin_locks: std::sync::Mutex::new(HashMap::new()),
            share_jobs: std::sync::Mutex::new(HashMap::new()),
            share_wait: share_job::SHARE_WAIT,
            write_locks: std::sync::Mutex::new(WriteLocks::default()),
            move_lock: tokio::sync::Mutex::new(()),
            #[cfg(any(test, feature = "testing"))]
            moves_waiting: std::sync::atomic::AtomicUsize::new(0),
            origin_provider_override: None,
            origin_provider_override_login: None,
            github_app: std::sync::RwLock::new(github_app::AppState::new()),
            app_clock: Arc::new(Instant::now),
            link_clock: Arc::new(Instant::now),
            github_link_invites: std::sync::Mutex::new(github::LinkInvites::default()),
            #[cfg(any(test, feature = "testing"))]
            app_store_lookup: None,
            backup_marks: Default::default(),
            restore_marks: Default::default(),
            restore_idle: Default::default(),
            restore_errors: Default::default(),
            restore_settled: Default::default(),
            takeovers: Default::default(),
            config_reader: Arc::new(ConfigReader::new()),
            origin_poll_failures: FailureWatch::new("origin poll"),
            backup_failures: FailureWatch::new("reflection backup"),
            restore_failures: FailureWatch::new("reflection restore"),
            move_failures: FailureWatch::new("evolve home move"),
            host_renew_failures: FailureWatch::new("host lock renewal"),
            coedit_save_failures: FailureWatch::new("co-editing save"),
            team_record_failures: FailureWatch::new("team record read"),
            origin_state_failures: FailureWatch::new("origin state read"),
            unreadable_engrams: Default::default(),
            backup_held: Default::default(),
            backup_archived_logged: Default::default(),
            backup_full_logged: Default::default(),
            reflection_walks: Default::default(),
            page_facts: Default::default(),
            origins_dir_override: None,
            state_dir_override: None,
            connect_auth: Arc::new(RealConnectAuth),
            pending_connect: std::sync::Mutex::new(None),
            token_store_dir_override: None,
            github_tokens: Arc::default(),
            github_tokens_missing: std::sync::Mutex::default(),
            personal_refresh: std::sync::Mutex::default(),
            token_writes: Arc::default(),
            origin_poller: poller::OriginPollerState::default(),
            routing_virtual: std::sync::RwLock::new(BTreeMap::new()),
            virtual_read_only: std::sync::RwLock::new(BTreeSet::new()),
            routing_virtual_hints: std::sync::RwLock::new(BTreeMap::new()),
            names: std::sync::RwLock::new((0, Arc::default())),
            names_generation: std::sync::atomic::AtomicU64::new(0),
            names_stale: std::sync::atomic::AtomicBool::new(true),
            virtual_names_loaded: std::sync::atomic::AtomicBool::new(false),
            virtual_domain_names: std::sync::RwLock::new(BTreeMap::new()),
            #[cfg(any(test, feature = "testing"))]
            spelling_replaces: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            spelling_push_fault: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            granted_name_checks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(any(test, feature = "testing"))]
            adoptions: std::sync::atomic::AtomicU64::new(0),
            activity: Arc::default(),
            list_subscribers: Arc::default(),
            changes: crate::changes::ChangeBus::new(),
            domain_admin: tokio::sync::Mutex::new(()),
            join_fence: tokio::sync::RwLock::new(()),
            collab: std::sync::OnceLock::new(),
            domain_access: std::sync::OnceLock::new(),
            usage: std::sync::OnceLock::new(),
            rename_accounts: std::sync::OnceLock::new(),
            domain_access_unavailable: std::sync::OnceLock::new(),
            domain_access_absent: std::sync::OnceLock::new(),
            github_governor: std::sync::OnceLock::new(),
            app_loading: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            sources: std::sync::OnceLock::new(),
            web_origin: std::sync::OnceLock::new(),
            display_names: std::sync::OnceLock::new(),
            backup_editors: std::sync::Mutex::new(()),
            history: Default::default(),
            joins: Arc::new(crate::join::Joins::default()),
            rename_pause: crate::rename::RenamePause::default(),
            rename_slot: std::sync::Mutex::new(None),
            adoption_failures: std::sync::Mutex::new(HashMap::new()),
            adoption_lock: tokio::sync::Mutex::new(()),
            rename_nudged: std::sync::Mutex::new(HashSet::new()),
            names_frozen: std::sync::atomic::AtomicBool::new(false),
            holds_state_dir: std::sync::atomic::AtomicBool::new(true),
            machine_owner: None,
            #[cfg(any(test, feature = "testing"))]
            rename_fail_after: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            asset_move_fault: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            reflection_index_fault: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "testing"))]
            write_hold: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            join_hold: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            adoption_hold: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            take_in_hold: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            removal_hold: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            rename_hold: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            rename_drain_wait: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            fail_hidden_domains: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Arm a one-shot failure of the next source edit, on its far side.
    ///
    /// A test seam, and the only one in this file. It stands for one thing - a
    /// fault at the moment the source's bytes are committed - and each storage
    /// kind answers that differently, which is the whole point of arming it:
    ///
    /// - a **file** domain fails the reindex that follows the rename, so the
    ///   bytes are already on disk and nothing may be undone;
    /// - a **virtual** domain is handed a compare-and-swap token nothing can
    ///   match, so the store raises its own conflict and rolls the transaction
    ///   back, exactly as a concurrent edit would, and the caller may undo
    ///   whatever it wrote first.
    ///
    /// Neither is reachable from a test any other way: a rename either happens
    /// or does not, a real concurrent edit cannot be timed to land between one
    /// call's read and its write, and every input-shaped failure of the reindex
    /// is refused earlier by [`Engine::plan_split`]. The seam exists because
    /// [`Engine::split_engram_as`] must never undo its own new engram once the
    /// source has been rewritten, and must still undo it when the source is
    /// untouched, and an invariant nothing exercises is an invariant that rots.
    ///
    /// Nothing in the daemon, the CLI or the MCP surface calls this, and the two
    /// branches that read it are one relaxed swap each, one per storage kind. It
    /// is consumed by the next source edit on any domain rather than by the next
    /// split, so arm it immediately before the call under test.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_next_source_edit(&self) {
        self.fail_next_source_edit
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Make the next put-back of a draft start record fail, once, as a full disk
    /// would, leaving the clear that follows it to work. The other way to get
    /// there, a folder that refuses writes, fails the clear as well. Nothing in
    /// the daemon, the CLI or the MCP surface calls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_next_start_restore(&self) {
        self.fail_next_start_restore
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether [`Engine::fail_next_start_restore`] is armed, consuming the arming.
    /// Constant `false` outside a test build.
    pub(crate) fn take_failed_start_restore(&self) -> bool {
        #[cfg(any(test, feature = "testing"))]
        {
            self.fail_next_start_restore
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            false
        }
    }

    /// Make the next convergence pass fail at its start, once, as a pass that
    /// could not read what it needs would. Nothing in the daemon, the CLI or the
    /// MCP surface calls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_next_convergence(&self) {
        self.fail_next_convergence
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether [`Engine::fail_next_convergence`] is armed, consuming the arming.
    /// Constant `false` outside a test build.
    fn take_failed_convergence(&self) -> bool {
        #[cfg(any(test, feature = "testing"))]
        {
            self.fail_next_convergence
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            false
        }
    }

    /// Hold one of the convergence pass's drops of a draft for `millis` before it
    /// takes the draft's lock, once: the drop after the next `skip` ones. A test
    /// writes the draft in that window, and the drop must then see the new text
    /// and leave the row. Nothing in the daemon, the CLI or the MCP surface calls
    /// this.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_convergence_drop(&self, skip: u64, millis: u64) {
        self.hold_convergence_drop_skip
            .store(skip, std::sync::atomic::Ordering::Relaxed);
        self.hold_next_convergence_drop
            .store(millis, std::sync::atomic::Ordering::Relaxed);
    }

    /// The hold above, consuming the arming when its drop comes. Does nothing
    /// outside a test build.
    async fn take_convergence_drop_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            use std::sync::atomic::Ordering::Relaxed;
            if self.hold_next_convergence_drop.load(Relaxed) == 0 {
                return;
            }
            let skip = self.hold_convergence_drop_skip.load(Relaxed);
            if skip > 0 {
                self.hold_convergence_drop_skip.store(skip - 1, Relaxed);
                return;
            }
            let millis = self.hold_next_convergence_drop.swap(0, Relaxed);
            if millis > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
            }
        }
    }

    /// Make the next save of a moved start after a merge was written fail once,
    /// as a full disk would: the convergence pass's, or a merged resolve's.
    /// Nothing in the daemon, the CLI or the MCP surface calls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_next_merge_start(&self) {
        self.fail_next_merge_start
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Make a resolve's next settle of the deletion half of a move fail once,
    /// after its draft settled, as a change to that half in the meantime would.
    /// Nothing in the daemon, the CLI or the MCP surface calls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_next_half_settle(&self) {
        self.fail_next_half_settle
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Run `hook` once in the next fold, at `step`: the moments a pull can
    /// land while a fold runs. Nothing in the daemon, the CLI or the MCP
    /// surface calls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn at_next_fold_step(&self, step: FoldStep, hook: FoldHook) {
        self.fold_hooks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((step, hook));
    }

    /// Run `hook` once in the pass, after it decided that a draft file has
    /// landed and before it takes the file's lock: the moment an upload can
    /// land in between. Nothing in the daemon, the CLI or the MCP surface calls
    /// this.
    #[cfg(any(test, feature = "testing"))]
    pub fn before_next_file_settle(&self, hook: Box<dyn FnOnce() + Send>) {
        *self
            .file_settle_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Run what [`Engine::before_next_file_settle`] armed, once. Does nothing
    /// outside a test build.
    fn run_file_settle_hook(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let hook = self
                .file_settle_hook
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    /// Run what [`Engine::at_next_fold_step`] armed for `step`, once. Does
    /// nothing outside a test build.
    #[cfg_attr(
        not(any(test, feature = "testing")),
        allow(clippy::unused_async, unused_variables)
    )]
    pub(super) async fn run_fold_hook(&self, step: FoldStep) {
        #[cfg(any(test, feature = "testing"))]
        {
            let hook = {
                let mut hooks = self
                    .fold_hooks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                hooks
                    .iter()
                    .position(|(at, _)| *at == step)
                    .map(|i| hooks.remove(i).1)
            };
            if let Some(hook) = hook {
                hook().await;
            }
        }
    }

    /// Whether [`Engine::fail_next_half_settle`] is armed, consuming the arming.
    /// Constant `false` outside a test build.
    fn take_failed_half_settle(&self) -> bool {
        #[cfg(any(test, feature = "testing"))]
        {
            self.fail_next_half_settle
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            false
        }
    }

    /// Whether [`Engine::fail_next_merge_start`] is armed, consuming the arming.
    /// Constant `false` outside a test build.
    fn take_failed_merge_start(&self) -> bool {
        #[cfg(any(test, feature = "testing"))]
        {
            self.fail_next_merge_start
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            false
        }
    }

    /// Make the next resolution of a share's credential refuse as one for a
    /// caller who connected no personal GitHub identity does, once, even under
    /// a test's provider override, so the read-scope preview can be reached.
    /// Nothing in the daemon, the CLI or the MCP surface calls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn refuse_next_personal_credential(&self) {
        self.refuse_next_personal_credential
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether [`Engine::refuse_next_personal_credential`] is armed, consuming
    /// the arming. Constant `false` outside a test build.
    pub(super) fn take_refused_personal_credential(&self) -> bool {
        #[cfg(any(test, feature = "testing"))]
        {
            self.refuse_next_personal_credential
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            false
        }
    }

    /// Make the next scan for a rename question's old spellings fail, once,
    /// as a store error would. Nothing in the daemon, the CLI or the MCP
    /// surface calls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_next_rename_scan(&self) {
        self.fail_next_rename_scan
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Hold the next edit of a draft open between its read and its write, once,
    /// so a test can put a second writer of the same draft in that window.
    ///
    /// The lost update this exists to catch cannot be timed from outside: both
    /// writers are futures on one runtime, and whether the reader yields
    /// between its read and its write depends on whether an uncontended mutex
    /// happens to suspend. A sleep inside the window makes the interleaving a
    /// fact instead of a coincidence, which is what lets
    /// `a_capture_and_an_edit_of_one_draft_serialize` fail for the right reason
    /// when the arms take two different locks and pass when they take one.
    ///
    /// Armed for ONE edit and consumed by it, like the failure seam above, and
    /// compiled out of a released binary the same way.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_draft_edit(&self, millis: u64) {
        self.hold_next_draft_edit
            .store(millis, std::sync::atomic::Ordering::Relaxed);
    }

    /// Hold the next discard of a draft for `millis` between its first look at
    /// the draft and the draft lock it drops it under, once, so a test can
    /// edit the draft inside that window. Nothing in the daemon, the CLI or
    /// the MCP surface calls this.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_discard(&self, millis: u64) {
        self.hold_next_discard
            .store(millis, std::sync::atomic::Ordering::Relaxed);
    }

    /// The hold above, consuming the arming. Does nothing outside a test build.
    pub(super) async fn take_discard_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let millis = self
                .hold_next_discard
                .swap(0, std::sync::atomic::Ordering::Relaxed);
            if millis > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
            }
        }
    }

    /// The hold above, consuming the arming. Does nothing at all outside a test
    /// build, where the counter does not exist.
    async fn take_draft_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let millis = self
                .hold_next_draft_edit
                .swap(0, std::sync::atomic::Ordering::Relaxed);
            if millis > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
            }
        }
    }

    /// Gate the next move of a Reflection or an engram, or delete of a
    /// Reflection, between its screen for live rooms and its file lock, once,
    /// so a test can try to open a room inside that window. Returns
    /// `(entered, release)`: the verb notifies `entered` when it reaches the
    /// gate and then waits for `release`, so the test awaits `entered`, tries
    /// its room, and notifies `release`. Both are `Notify` permits, so either
    /// order is safe.
    ///
    /// R81: the screen cannot run under the file lock, which would take the
    /// registry lock after the file lock and reverse the order (registry, then
    /// session, then file). For a move the window is closed instead by a
    /// fence: the move closes the room and fences the document in one step
    /// under the registry lock, and a join inside the window is refused
    /// (`CollabSessions::close_for_move`). For a delete it is pinned, not
    /// closed: a room that opens inside the window meets the deletion as a
    /// conflict and keeps its text.
    ///
    /// Armed for ONE verb and consumed by it, and compiled out of a released
    /// binary like the seams above.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_room_screen_until(
        &self,
    ) -> (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let gate = RoomScreenGate {
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let handles = (gate.entered.clone(), gate.release.clone());
        *self.hold_next_room_screen.lock().unwrap() = Some(gate);
        handles
    }

    /// Hold the next walk of a full or named sync between its scan and its
    /// apply: it signals `entered` there and waits for `release`. Lets a test
    /// move the domain's host lock to another instance while a walk is in
    /// flight. Armed for one walk and consumed by it, and compiled out of a
    /// released binary like the seams above.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_apply_until(
        &self,
    ) -> (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let gate = RoomScreenGate {
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let handles = (gate.entered.clone(), gate.release.clone());
        *self.hold_next_apply.lock().unwrap() = Some(gate);
        handles
    }

    /// End every wait of [`Engine::sync`] before it compares a domain again
    /// that a reparse left without a stamp, as if the hour were over.
    #[cfg(any(test, feature = "testing"))]
    pub fn end_reparse_waits(&self) {
        for wait in self.reparse_waits.lock().unwrap().values_mut() {
            wait.until = std::time::Instant::now();
        }
    }

    /// Hold the reparse of the next file domain a sync or a reindex compares
    /// after a parser change, before its first batch: it signals `entered`
    /// there and waits for `release`. The domain counts as being compared
    /// then, so another sync leaves it alone. Lets a test see what goes on
    /// beside a reparse.
    /// Armed for one domain and consumed by it, and compiled out of a
    /// released binary like the seams above.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_reparse_until(
        &self,
    ) -> (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let gate = RoomScreenGate {
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let handles = (gate.entered.clone(), gate.release.clone());
        *self.hold_next_reparse.lock().unwrap() = Some(gate);
        handles
    }

    /// The per-path write lock of `abs`, the one every file write takes, so
    /// an integration test can hold it from outside and line writers up
    /// behind it in a known order (the lock is fair: first come, first
    /// served). Compiled out of a released binary like the seams below.
    #[cfg(any(test, feature = "testing"))]
    pub fn file_write_lock(&self, abs: &Path) -> Arc<tokio::sync::Mutex<()>> {
        self.write_lock(abs)
    }

    /// Hold the next try of an edit's live arm, or of an overwrite's,
    /// between its look at the room and its compose: it signals `entered` there and waits for `release`.
    /// Lets a test type into the room inside that window, which a real
    /// person's typing cannot be timed to hit. Armed for one try and consumed
    /// by it; a test that arms it again before it releases holds the next try
    /// too. Compiled out of a released binary like the seams above.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_live_compose_until(
        &self,
    ) -> (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let gate = RoomScreenGate {
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let handles = (gate.entered.clone(), gate.release.clone());
        *self.hold_next_live_compose.lock().unwrap() = Some(gate);
        handles
    }

    /// Hold the next fenced Reflection row commit after its files are
    /// written and before it reads the host lock: it signals `entered` there
    /// and waits for `release`. Lets a test move the domain's host lock to
    /// another instance in the window a paused host would leave. Armed for
    /// one commit and consumed by it, and compiled out of a released binary
    /// like the seams above.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_row_fence_until(
        &self,
    ) -> (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let gate = RoomScreenGate {
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let handles = (gate.entered.clone(), gate.release.clone());
        *self.hold_next_row_fence.lock().unwrap() = Some(gate);
        handles
    }

    /// The gate above, consuming the arming; returns at once when none is
    /// armed. Does nothing at all outside a test build.
    pub(super) async fn take_row_fence_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.hold_next_row_fence.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
    }

    /// Hold the next skill write that took its domain's skill name lock
    /// ([`Engine::skill_name_guard`]) after it checked the name or the skill
    /// limits and before it writes: it signals `entered` there and waits for
    /// `release`. Lets a test start a second writer inside that window.
    /// Armed for one write and consumed by it, and compiled out of a
    /// released binary like the seams above.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_skill_check_until(
        &self,
    ) -> (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let gate = RoomScreenGate {
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let handles = (gate.entered.clone(), gate.release.clone());
        *self.hold_next_skill_check.lock().unwrap() = Some(gate);
        handles
    }

    /// Hold the next manager fallback [`Engine::writes_manifest_as_manager`]
    /// lets through, after its answer and before it returns: it signals
    /// `entered` there and waits for `release`. Lets a test change what the
    /// identifier names between the surface's gate and the verb's own
    /// resolve. Armed for one answer and consumed by it, and compiled out of
    /// a released binary like the seams above.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_manager_admission_until(
        &self,
    ) -> (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let gate = RoomScreenGate {
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let handles = (gate.entered.clone(), gate.release.clone());
        *self.hold_next_manager_admission.lock().unwrap() = Some(gate);
        handles
    }

    /// The gate above, consuming the arming; returns at once when none is
    /// armed. Does nothing at all outside a test build.
    async fn take_manager_admission_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.hold_next_manager_admission.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
    }

    /// The gate above, consuming the arming; returns at once when none is
    /// armed. Does nothing at all outside a test build.
    pub(super) async fn take_skill_check_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.hold_next_skill_check.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
    }

    /// The gate above, consuming the arming; returns at once when none is
    /// armed. Does nothing at all outside a test build.
    pub(super) async fn take_live_compose_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.hold_next_live_compose.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
    }

    /// Hold the next share that opened or amended a proposal after the forge
    /// took it and before it records what the proposal holds of each draft: it
    /// signals `entered` there and waits for `release`. Lets a test edit a
    /// draft inside that window, which a person's typing cannot be timed to
    /// hit. Armed for one share and consumed by it, and compiled out of a
    /// released binary like the seams above.
    #[cfg(any(test, feature = "testing"))]
    pub fn hold_next_proposal_record_until(
        &self,
    ) -> (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ) {
        let gate = RoomScreenGate {
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
            release: std::sync::Arc::new(tokio::sync::Notify::new()),
        };
        let handles = (gate.entered.clone(), gate.release.clone());
        *self.hold_next_proposal_record.lock().unwrap() = Some(gate);
        handles
    }

    /// The gate above, consuming the arming; returns at once when none is
    /// armed. Does nothing at all outside a test build.
    async fn take_proposal_record_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.hold_next_proposal_record.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
    }

    /// The gate above, consuming the arming; returns at once when none is
    /// armed. Does nothing at all outside a test build.
    pub(crate) async fn take_apply_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.hold_next_apply.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
    }

    /// The gate above, consuming the arming; returns at once when none is
    /// armed. Does nothing at all outside a test build.
    pub(crate) async fn take_reparse_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.hold_next_reparse.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
    }

    /// The gate above, consuming the arming; returns at once when none is
    /// armed. Does nothing at all outside a test build.
    async fn take_room_screen_hold(&self) {
        #[cfg(any(test, feature = "testing"))]
        {
            let gate = self.hold_next_room_screen.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
        }
    }

    /// Whether the failure seam is armed, consuming the arming. Constant
    /// `false` outside a test build, where the flag does not exist: the two
    /// source-edit branches then compile to what they would have been without a
    /// seam at all.
    fn take_armed_failure(&self) -> bool {
        #[cfg(any(test, feature = "testing"))]
        {
            self.fail_next_source_edit
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            false
        }
    }

    /// How many engram moves wait for the one running in this process.
    #[cfg(any(test, feature = "testing"))]
    pub fn moves_waiting(&self) -> usize {
        self.moves_waiting
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Take the process's move lock; see `move_lock`.
    async fn lock_moves(&self) -> tokio::sync::MutexGuard<'_, ()> {
        #[cfg(any(test, feature = "testing"))]
        {
            struct Waiting<'a>(&'a std::sync::atomic::AtomicUsize);
            impl Drop for Waiting<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            self.moves_waiting
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _waiting = Waiting(&self.moves_waiting);
            self.move_lock.lock().await
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            self.move_lock.lock().await
        }
    }

    /// Make the next compare and swap of a move's rewrite of a virtual linker
    /// lose once, the way it loses when another instance wrote the row in
    /// between, so the retry that applies the rewrite again to the stored row
    /// can be driven. A real lost race cannot be timed from a test. Unlike
    /// [`Engine::fail_next_source_edit`], which stands for a conflict and is
    /// never retried, this stands for a race.
    #[cfg(any(test, feature = "testing"))]
    pub fn lose_next_relink_swap(&self) {
        self.lose_next_relink_swap
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The arming above, consumed. `false` outside a test build.
    fn take_lost_relink_swap(&self) -> bool {
        #[cfg(any(test, feature = "testing"))]
        {
            self.lose_next_relink_swap
                .swap(false, std::sync::atomic::Ordering::Relaxed)
        }
        #[cfg(not(any(test, feature = "testing")))]
        {
            false
        }
    }

    /// Install the co-editing registry, so a removal can close the rooms of the
    /// domain it unregisters.
    ///
    /// Held as a `Weak`: the registry owns an `Arc<Engine>`, so a strong handle
    /// here would be a cycle neither half ever drops. Called once, by
    /// `RestState::new`, which is the only thing that builds a registry. A
    /// second call is ignored, for the reason
    /// [`Engine::set_domain_access`] gives.
    pub fn set_collab_sessions(&self, sessions: &Arc<crate::collab::session::CollabSessions>) {
        let _ = self.collab.set(Arc::downgrade(sessions));
    }

    /// The open co-editing rooms, or `None` on every engine that serves no web
    /// surface - a one-shot CLI command, the embedded stdio stack, most tests.
    ///
    /// `None` is what makes those installs byte-identical to their old selves:
    /// no registry, no rooms, so every read and every edit takes the file or
    /// the row path it always took.
    fn collab_rooms(&self) -> Option<Arc<crate::collab::session::CollabSessions>> {
        self.collab.get().and_then(std::sync::Weak::upgrade)
    }

    /// Where a closing co-editing room keeps a text it could not save:
    /// `<state dir>/kept`. `None` when this process knows no state
    /// directory; under the test seam that is any engine built without
    /// [`Engine::with_state_dir`], so a test never writes into the
    /// developer's own state folder.
    pub(crate) fn kept_dir(&self) -> Option<PathBuf> {
        self.journal_state_dir()
            .ok()
            .map(|dir| dir.join(crystalline_core::kept::KEPT_DIR))
    }

    /// Hold the domain-admin lock for the whole of a registration or a removal.
    ///
    /// One lock on the engine rather than one per surface: REST's create takes
    /// it, [`Engine::unregister_domain`] takes it, and both surfaces reach the
    /// same verbs, so a lock held by only one of them would serialize only that
    /// one. See the field for what it does not close.
    ///
    /// Lock order where both are taken (a removal): this one, then
    /// [`Engine::fence_joins`]. Nothing else takes both.
    pub async fn domain_admin(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.domain_admin.lock().await
    }

    /// Raise the join fence: while this guard lives, no collab upgrade may open
    /// a room, because [`Engine::join_pass`] is what the upgrade route waits on
    /// before it joins.
    ///
    /// Held by a removal across its sweep and the unregistration, which is what
    /// makes the sweep final rather than a snapshot: a join already in flight
    /// finishes and inserts its room before the guard is granted (so the sweep
    /// collects it), and a join that arrives afterwards waits, then finds a
    /// domain that no longer exists and is refused. Process-wide rather than
    /// per-domain because a removal is short and a second primitive per domain
    /// name would buy nothing measurable.
    pub async fn fence_joins(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.join_fence.write().await
    }

    /// The pass a collab upgrade holds across its join, so a join and a removal
    /// of the same domain cannot interleave. See [`Engine::fence_joins`] for
    /// the argument this half completes; the guard is dropped as soon as the
    /// join returns, never held across the socket's life.
    pub async fn join_pass(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.join_fence.read().await
    }

    /// Install the private-domain resolver. Called once, when the HTTP surface
    /// starts and the accounts store it reads exists.
    ///
    /// A second call is ignored rather than refused: the surfaces that build a
    /// router are the only callers, and an engine that already knows how to
    /// resolve a scope must not have that authority replaced by a later,
    /// possibly different, store.
    pub fn set_domain_access(&self, access: Arc<crate::scope::DomainAccess>) {
        let _ = self.domain_access.set(access);
    }

    /// Count the people who use this server with `usage`. A second call is
    /// ignored.
    pub fn set_usage(&self, usage: Arc<crystalline_identity::usage::Usage>) {
        let _ = self.usage.set(usage);
    }

    /// Where a surface says that an account did something, or `None` while
    /// the usage metrics are off: then nothing is counted, stored or read.
    pub fn usage(&self) -> Option<&crystalline_identity::usage::Usage> {
        self.usage.get().map(Arc::as_ref)
    }

    /// Hand a rename the accounts it moves records in, without installing
    /// them as the resolver: what a standalone command on Postgres does
    /// before it finishes a rename an earlier run left half done. The
    /// installed resolver wins when there is one. A second call is ignored.
    pub fn set_rename_accounts(&self, access: Arc<crate::scope::DomainAccess>) {
        let _ = self.rename_accounts.set(access);
    }

    /// Record that this stack tried to install the private-domain resolver
    /// and could not, with why (the accounts store did not open). From then
    /// on, until a resolver is installed, a Reflection source outside its
    /// page's domain is refused and the queue names every such source, since
    /// nobody here knows who reads which domain. A second call is ignored.
    pub fn set_domain_access_unavailable(&self, why: String) {
        let _ = self.domain_access_unavailable.set(why);
    }

    /// Record that this stack found no accounts store at `path` when it
    /// started: no account and no private domain exist, so every reader of
    /// one domain reads the next. Should the file appear while the stack
    /// runs, the readers are unknown and Reflection sources outside a page's
    /// domain are refused until a restart. A second call is ignored.
    pub fn set_domain_access_absent(&self, path: std::path::PathBuf) {
        let _ = self.domain_access_absent.set(path);
    }

    /// Install this machine's sources. A no-op on a second call.
    pub fn set_sources(&self, sources: Arc<crystalline_remote::SourceSet>) {
        let _ = self.sources.set(sources);
    }

    /// This machine's sources, when any were installed.
    pub fn sources(&self) -> Option<Arc<crystalline_remote::SourceSet>> {
        self.sources.get().cloned()
    }

    /// The local domains hidden while their source is connected (decision
    /// D19): a copy of a mounted domain, or a late local name a source gave
    /// out first. Every read answers them as unregistered, and a source that
    /// is down keeps them hidden: a hidden copy is never an offline fallback.
    pub fn shadowed_domains(&self) -> HashSet<String> {
        let mut shadowed: HashSet<String> = self
            .sources()
            .map(|s| s.shadowed().into_iter().collect())
            .unwrap_or_default();
        // The local copy a call picked by name is reachable for that call.
        if let Some(picked) = crate::hidden_pick::reached() {
            shadowed.remove(&picked);
        }
        shadowed
    }

    /// Refuse a write into a local domain a connected server hides, in the
    /// words a domain nobody registered gets: a write never lands in the
    /// hidden copy in the server's place, whatever the caller's scope
    /// (decision D19). Every write view starts here.
    pub(crate) fn refuse_shadowed(&self, name: &str) -> Result<()> {
        let shadowed = self.shadowed_domains();
        if shadowed.contains(name) {
            self.domain_entry_scoped(name, &shadowed)?;
        }
        Ok(())
    }

    /// Refuse removing or renaming a local domain a connected server hides,
    /// for the machine owner in the words `status` uses for it: a hidden copy
    /// stays as it is until its source is disconnected (decision D19). Any
    /// other caller is answered by the ownership gate, which answers a hidden
    /// domain as one nobody registered. `spelling` may be an alias or the
    /// canonical name: it is resolved first, hidden domains included.
    pub(crate) async fn refuse_hidden_admin(
        &self,
        spelling: &str,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        if !matches!(scope, crate::scope::Scope::Unrestricted) {
            return Ok(());
        }
        let Some(sources) = self.sources() else {
            return Ok(());
        };
        let table = sources.table();
        if table.shadowed.is_empty() {
            return Ok(());
        }
        let names = self.name_table_now().await;
        let name = names.resolve(spelling).unwrap_or(spelling);
        if crate::hidden_pick::reached().as_deref() == Some(name) {
            return Ok(());
        }
        match table.hidden(name).next() {
            Some(hidden) => Err(EngineError::Conflict(crystalline_remote::hidden_sentence(
                hidden,
            ))),
            None => Ok(()),
        }
    }

    /// This machine's registered domains as the mount table reads them: the
    /// name, its machine-local aliases and its origin identity.
    pub fn local_domains(&self) -> Vec<crystalline_remote::LocalDomain> {
        self.registered_domain_entries()
            .into_iter()
            .map(|(name, entry)| crystalline_remote::LocalDomain {
                origin: self.origin_identity_of(&name),
                aliases: entry.aliases.clone(),
                name,
            })
            .collect()
    }

    /// Tell the sources this machine's domains changed, so a copy registered
    /// or removed just now is hidden or shown at once rather than at the next
    /// poll.
    pub fn sync_sources_local(&self) {
        if let Some(sources) = self.sources() {
            sources.set_local(self.local_domains());
        }
    }

    /// The source that holds `name` on this machine: the one that mounts
    /// it, or the one whose `sources.json` record keeps it for a domain it
    /// does not offer right now (decision D13: a name, once given, stays
    /// that source's). `None` when no source holds it or none is installed.
    pub fn mount_holder(&self, name: &str) -> Option<String> {
        self.sources()?.holder_of(name)
    }

    /// The name a new local domain gets when a source holds `wanted` (it
    /// mounts it, or keeps it reserved): `<wanted>-local`, counted up past
    /// anything taken (decision D13). `wanted` itself when no source holds
    /// it, and when a domain of that name is already registered here: an
    /// existing registration keeps its name, so adopting it again never
    /// registers a second one.
    pub fn beside_mounts(&self, wanted: &str) -> String {
        let Some(sources) = self.sources() else {
            return wanted.to_string();
        };
        let registered = self.registered_domain_entries();
        if registered.contains_key(wanted) || sources.holder_of(wanted).is_none() {
            return wanted.to_string();
        }
        let table = sources.table();
        let held: BTreeSet<String> = table
            .mounts
            .iter()
            .map(|m| m.local.clone())
            .chain(
                sources
                    .records()
                    .into_iter()
                    .flat_map(|s| s.mounts.into_iter().map(|m| m.local)),
            )
            .collect();
        let names = self.names.read().unwrap().1.clone();
        let free = |name: &str| {
            !held.contains(name)
                && !registered.contains_key(name)
                // Nor one that differs from a domain's name only in letter
                // case: the two would share one state folder.
                && case_twin(name, None, registered.iter()).is_none()
                && !registered
                    .values()
                    .any(|entry| entry.aliases.iter().any(|alias| alias == name))
                && names.resolve(name).is_none()
                && self.overlay.env_domain(name).is_none()
        };
        let base = format!("{wanted}-{}", crystalline_remote::LOCAL_SUFFIX);
        if free(&base) {
            return base;
        }
        (2..)
            .map(|n| format!("{base}-{n}"))
            .find(|name| free(name))
            .expect("an unbounded count finds a free name")
    }

    /// What the mounts did to a new local domain: the name
    /// [`Engine::beside_mounts`] gave it when a source held `wanted`, and
    /// whether it is hidden at once (the same domain as a mount, by its
    /// origin, or a name a source gave out first).
    pub(crate) fn mount_notes(
        &self,
        wanted: &str,
        name: &str,
    ) -> Vec<crystalline_remote::MountNote> {
        let Some(sources) = self.sources() else {
            return Vec::new();
        };
        let mut notes = Vec::new();
        if name != wanted
            && let Some(source) = sources.holder_of(wanted)
        {
            notes.push(crystalline_remote::MountNote::Renamed {
                wanted: wanted.to_string(),
                name: name.to_string(),
                source,
            });
        }
        for hidden in sources.table().hidden(name) {
            notes.push(match hidden.reason {
                crystalline_remote::HiddenReason::Copy => {
                    crystalline_remote::MountNote::HiddenCopy {
                        name: name.to_string(),
                        source: hidden.source.clone(),
                    }
                }
                crystalline_remote::HiddenReason::Collision => {
                    crystalline_remote::MountNote::Collision {
                        name: name.to_string(),
                        source: hidden.source.clone(),
                    }
                }
            });
        }
        notes
    }

    /// Add [`Engine::mount_notes`] to a new local domain's report, joined to
    /// a `note` it already carries. The source is named only for the machine
    /// owner ([`crate::scope::Scope::Unrestricted`]): which servers this
    /// machine is connected to is not anybody else's business.
    pub(crate) fn note_beside_mounts(
        &self,
        result: &mut Value,
        wanted: &str,
        name: &str,
        scope: &crate::scope::Scope,
    ) {
        let owner = matches!(scope, crate::scope::Scope::Unrestricted);
        let mut notes: Vec<String> = self
            .mount_notes(wanted, name)
            .iter()
            .map(|note| note.render(owner))
            .collect();
        if notes.is_empty() {
            return;
        }
        if let Some(earlier) = result.get("note").and_then(Value::as_str) {
            notes.insert(0, earlier.trim_end_matches('.').to_string());
        }
        result["note"] = json!(notes.join(". "));
    }

    /// The origin rule the HTTP surface was built with, installed once by
    /// `http_base`. It is what answers a local caller's `service.public_url`
    /// (the value the daemon STARTED with, so a runtime configure of the key
    /// changes nothing until the next start, on every surface at once) and an
    /// HTTP caller's derived origin.
    pub fn set_web_origin(&self, rule: Arc<dyn crate::web_url::WebOrigin>) {
        let _ = self.web_origin.set(rule);
    }

    /// Where this instance's pages are, for a caller on this machine: the
    /// stdio bridge, the daemon's own socket, the CLI through the control
    /// socket.
    pub fn local_web_base(&self) -> crate::web_url::WebBase {
        let config = self.config.read().unwrap();
        // With a rule installed its snapshot is the answer; without one (a
        // standalone CLI run, the embedded stack) there is no HTTP surface to
        // disagree with, so the live config is read.
        let public_url = match self.web_origin.get() {
            Some(rule) => rule.public_url().map(str::to_string),
            None => config.service_public_url().map(str::to_string),
        };
        crate::web_url::local_base(
            public_url.as_deref(),
            crate::serving::serve_intent().map(|intent| &intent.http),
            config.ui_enabled(),
        )
    }

    /// Where this instance's pages are, for the HTTP caller these headers came
    /// from.
    pub fn request_web_base(&self, headers: &http::HeaderMap) -> crate::web_url::WebBase {
        let ui_enabled = self.config.read().unwrap().ui_enabled();
        match self.web_origin.get() {
            Some(rule) => rule.request_base(headers, ui_enabled),
            None => crate::web_url::WebBase::Unresolved,
        }
    }

    /// Arm (`true`) or disarm a failure of every [`Engine::hidden_domains`]
    /// call, the answer a locked or unreadable accounts store gives.
    #[cfg(any(test, feature = "testing"))]
    pub fn fail_hidden_domains(&self, on: bool) {
        self.fail_hidden_domains
            .store(on, std::sync::atomic::Ordering::SeqCst);
    }

    /// The private domains `scope` may not see, or `None` for no filtering at
    /// all.
    ///
    /// `None` in two cases, which are the same case in practice: no resolver is
    /// installed (a one-shot CLI command, the embedded stdio stack, a test
    /// engine - all of which are the machine owner), or the scope is
    /// [`Scope::Unrestricted`]. Everything else gets a set to subtract, empty
    /// on an installation where nobody has made a domain private.
    ///
    /// An account whose instance knowledge level is `none` reads no shared
    /// domain, so for it the set also holds every registered domain that is
    /// not private ([`DomainVisibility::shared_hidden`], expanded here because
    /// only the engine holds the registrations).
    ///
    /// The privacy answer alone, and it is not the serving screen. A read that
    /// answers from the index takes [`Engine::hidden_for`], which adds the
    /// domains whose rows outlived their registration; this one is for a caller
    /// reasoning about who may see what rather than about what may be served.
    ///
    /// [`Scope::Unrestricted`]: crate::scope::Scope::Unrestricted
    /// [`DomainVisibility::shared_hidden`]: crate::scope::DomainVisibility::shared_hidden
    pub async fn hidden_domains(
        &self,
        scope: &crate::scope::Scope,
    ) -> Result<Option<HashSet<String>>> {
        let hidden = self.hidden_domains_by_rights(scope).await?;
        // An unattended request reads less than its rights allow
        // (`crate::read_limit`): the limit is added to every answer, also the
        // machine owner's, whose rights hide nothing.
        Ok(match (hidden, crate::read_limit::hidden()) {
            (hidden, None) => hidden,
            (None, Some(limit)) => Some(limit),
            (Some(mut hidden), Some(limit)) => {
                hidden.extend(limit);
                Some(hidden)
            }
        })
    }

    /// [`Engine::hidden_domains`] by the caller's rights alone.
    async fn hidden_domains_by_rights(
        &self,
        scope: &crate::scope::Scope,
    ) -> Result<Option<HashSet<String>>> {
        #[cfg(any(test, feature = "testing"))]
        if self
            .fail_hidden_domains
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(EngineError::Internal("armed".to_string()));
        }
        let Some(access) = self.domain_access.get() else {
            return Ok(None);
        };
        if matches!(scope, crate::scope::Scope::Unrestricted) {
            return Ok(None);
        }
        let visibility = self
            .visibility_in(access, scope)
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        let Some(mut hidden) = visibility.hidden else {
            return Ok(None);
        };
        // Knowledge `none` on the instance: no shared domain is an engram
        // answer for this account. The accounts store cannot list them; the
        // registrations can.
        if visibility.shared_hidden {
            hidden.extend(
                self.registered_domain_names()
                    .into_iter()
                    .filter(|name| !visibility.private.contains(name)),
            );
        }
        Ok(Some(hidden))
    }

    /// Which domain names `scope` may hear about, as a filter that holds
    /// without the registrations: a listener that keeps it for a while (the
    /// event stream) asks this rather than [`Engine::hidden_domains`],
    /// whose set is complete only for the domains registered when it was
    /// built. For an account whose instance knowledge level is `none` it is
    /// an allowlist of the private domains it reads, so a shared domain
    /// registered later stays out.
    ///
    /// [`DomainScreen::All`](crate::scope::DomainScreen::All) when no
    /// resolver is installed and for the machine owner. The same armed
    /// failure seam as [`Engine::hidden_domains`].
    pub async fn domain_screen(
        &self,
        scope: &crate::scope::Scope,
    ) -> Result<crate::scope::DomainScreen> {
        #[cfg(any(test, feature = "testing"))]
        if self
            .fail_hidden_domains
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(EngineError::Internal("armed".to_string()));
        }
        let Some(access) = self.domain_access.get() else {
            return Ok(crate::scope::DomainScreen::All);
        };
        if matches!(scope, crate::scope::Scope::Unrestricted) {
            return Ok(crate::scope::DomainScreen::All);
        }
        Ok(self
            .visibility_in(access, scope)
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))?
            .screen())
    }

    /// What `scope` may do on one domain, for a surface that has to refuse a
    /// write rather than hide the domain.
    ///
    /// [`DomainRight::Own`] when no resolver is installed, which is the same
    /// answer [`Engine::hidden_domains`] gives on that engine: a one-shot CLI
    /// command, the embedded stdio stack and a test engine are all the machine
    /// owner. A resolver that cannot answer is an error rather than a
    /// permissive default - a write that cannot learn what its caller may do
    /// refuses instead of proceeding on an assumption, exactly as the REST
    /// write gate does.
    ///
    /// [`DomainRight::Own`]: crate::scope::DomainRight::Own
    pub async fn domain_right(
        &self,
        scope: &crate::scope::Scope,
        domain: &str,
    ) -> Result<crate::scope::DomainRight> {
        let Some(access) = self.domain_access.get() else {
            return Ok(crate::scope::DomainRight::Own);
        };
        let scope = &self.scope_on(scope, domain);
        access.right(scope, domain).await.map_err(|e| {
            EngineError::Internal(format!("this domain's membership is unreadable: {e:#}"))
        })
    }

    /// What `scope` may do on one domain when the request is a write: the
    /// domain answer capped by the instance role, which is the rule the JSON
    /// API has always applied and the one the MCP write gate reads here.
    ///
    /// Same two special cases [`Engine::domain_right`] carries, for the same
    /// reasons: no resolver installed is the machine owner, and a resolver that
    /// cannot answer is an error rather than a permissive default.
    pub async fn write_right(
        &self,
        scope: &crate::scope::Scope,
        domain: &str,
    ) -> Result<crate::scope::DomainRight> {
        let Some(access) = self.domain_access.get() else {
            return Ok(crate::scope::DomainRight::Own);
        };
        let scope = &self.scope_on(scope, domain);
        access.write_right(scope, domain).await.map_err(|e| {
            EngineError::Internal(format!("this domain's membership is unreadable: {e:#}"))
        })
    }

    /// The `reflection` switch a domain's MANIFEST declares on disk. A
    /// virtual domain has no folder to hold a Reflection, so it is always
    /// off (switching it on is refused). In a review-mode domain the
    /// folder's MANIFEST decides, never a draft of it.
    pub fn reflection_switch(&self, domain: &str) -> crystalline_core::ReflectionSwitch {
        match self.read_source(domain) {
            ContentSource::File { root } => crystalline_core::reflection_at(&root),
            ContentSource::Virtual => crystalline_core::ReflectionSwitch::Off,
        }
    }

    /// The domain's Reflection mode in effect: `Effective` when switched on
    /// and no engram is left under `reflections/`, `Off` otherwise (pending
    /// included). The MANIFEST is read first, so a domain without a
    /// Reflection costs no store read. Then the index is asked two questions
    /// under one store lock (`Engine::recorded_paths`): a domain that
    /// records engram rows and none under the folder is `Effective` with no
    /// file read (unless the folder is spelled twice); otherwise
    /// [`crystalline_index::reflection_mode`] decides over the rows under the
    /// folder, the call the sync makes, so the engine and the sync never
    /// disagree, and a domain the index holds no row of takes its disk
    /// fallback. The file reads run on the blocking pool, never under the
    /// store lock.
    pub async fn reflection_mode(&self, domain: &str) -> Result<crystalline_core::ReflectionMode> {
        let ContentSource::File { root } = self.read_source(domain) else {
            return Ok(crystalline_core::ReflectionMode::Off);
        };
        if crystalline_core::reflection_at(&root) == crystalline_core::ReflectionSwitch::Off {
            return Ok(crystalline_core::ReflectionMode::Off);
        }
        let recorded = self.recorded_paths(domain, &root).await?;
        // The spelling check and the predicate read the disk (the root's
        // entries, the recorded files, or the folder on an empty index):
        // blocking IO, so off the runtime's workers.
        tokio::task::spawn_blocking(move || {
            if recorded.nothing_pending(&root) {
                crystalline_core::ReflectionMode::Effective
            } else {
                crystalline_index::reflection_mode(&root, recorded.under_reflections.iter())
            }
        })
        .await
        .map_err(|e| {
            EngineError::Internal(format!(
                "the Reflection mode of '{domain}' could not be read: {e}"
            ))
        })
    }

    /// What the index records of `domain`'s engram rows, as much as a
    /// Reflection gate needs (R82): whether it holds any base row, and the
    /// base rows under `reflections/` in any letter case. Never the whole
    /// stamp map: up to [`UNDER_REFLECTIONS_PROBE`] rows are read, and only a
    /// domain with that many engrams under the folder (a pending switch,
    /// whose refusal names them all) reads the rest, through the read
    /// connections.
    ///
    /// Remembered per domain (R83, [`PendingEntry`]): an entry filled under
    /// the domain's current generation, its `root` and its MANIFEST's stamp
    /// answers without the store lock. The generation is read before
    /// anything else, so rows that changed while they were read are stored
    /// under a number the change's announce has already moved past.
    pub(crate) async fn recorded_paths(&self, domain: &str, root: &Path) -> Result<RecordedPaths> {
        let generation = self.reflection_generation(domain);
        let manifest = manifest_stamp(root);
        if let Some(recorded) = self.remembered_paths(domain, generation, root, manifest) {
            return Ok(recorded);
        }
        // Reads only, through the read connections: an automation status
        // asks this on every poll once the entry expired, and the answer is
        // only remembered, never written.
        let shared = self.store_is_shared().await;
        let (recorded, domain_id) = {
            let store = self.reader();
            let Some(id) = store.domain_id(domain).await? else {
                return Ok(RecordedPaths::default());
            };
            let mut under_reflections = store
                .engram_rows_under_reflections(id, UNDER_REFLECTIONS_PROBE)
                .await?;
            if under_reflections.len() >= UNDER_REFLECTIONS_PROBE {
                #[cfg(any(test, feature = "testing"))]
                self.recorded_path_loads
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                under_reflections = store.engram_rows_under_reflections(id, usize::MAX).await?;
            }
            // A row under the folder is a row: the second question only when
            // there is none.
            let any = !under_reflections.is_empty() || store.has_engram_rows(id).await?;
            (
                RecordedPaths {
                    any,
                    under_reflections,
                },
                id,
            )
        };
        self.pending_cache.lock().unwrap().insert(
            domain.to_string(),
            PendingEntry {
                generation,
                root: root.to_path_buf(),
                manifest,
                at: std::time::Instant::now(),
                shared,
                domain_id,
                recorded: recorded.clone(),
            },
        );
        Ok(recorded)
    }

    /// The rows [`Engine::recorded_paths`] remembers of `domain`, when its
    /// entry still holds: the same generation, root and MANIFEST stamp, and
    /// on a shared database younger than [`crate::changes::VISIBILITY_TTL`].
    fn remembered_paths(
        &self,
        domain: &str,
        generation: u64,
        root: &Path,
        manifest: Option<(u64, i64)>,
    ) -> Option<RecordedPaths> {
        self.remembered(domain, generation, root, manifest, |entry| {
            entry.recorded.clone()
        })
    }

    /// The index row id of `domain` that [`Engine::recorded_paths`]
    /// remembered with its rows, under the same rule: the same generation,
    /// root and MANIFEST stamp, and on a shared database younger than
    /// [`crate::changes::VISIBILITY_TTL`]. A removal, a collection and a
    /// rename move the generation on, so an id whose row went is never
    /// answered. `None` while a rename pauses the domain, whose row is
    /// looked up fresh ([`Engine::domain_source`]).
    ///
    /// What the window costs on a shared postgres: another instance's
    /// removal or collection of the row is not announced here, so for up to
    /// [`crate::changes::VISIBILITY_TTL`] (10 s) the gate can answer the
    /// dropped row's id. A page read then shows its sources as missing, and
    /// a page write fails on the foreign key after the file is on disk; the
    /// next sync indexes that file under the row it makes.
    pub(crate) fn remembered_domain_id(&self, domain: &str, root: &Path) -> Option<DomainId> {
        if self.is_renaming(domain) {
            return None;
        }
        let generation = self.reflection_generation(domain);
        let manifest = manifest_stamp(root);
        self.remembered(domain, generation, root, manifest, |entry| entry.domain_id)
    }

    /// One field of `domain`'s remembered entry, when the entry still holds.
    fn remembered<T>(
        &self,
        domain: &str,
        generation: u64,
        root: &Path,
        manifest: Option<(u64, i64)>,
        pick: impl FnOnce(&PendingEntry) -> T,
    ) -> Option<T> {
        let cache = self.pending_cache.lock().unwrap();
        let entry = cache.get(domain)?;
        let fresh = entry.generation == generation
            && entry.root == root
            && manifest.is_some()
            && entry.manifest == manifest
            && (!entry.shared || entry.at.elapsed() < crate::changes::VISIBILITY_TTL);
        fresh.then(|| pick(entry))
    }

    /// The domain's generation: see [`Engine::bump_reflection_generation`].
    fn reflection_generation(&self, domain: &str) -> u64 {
        self.reflection_generations
            .lock()
            .unwrap()
            .get(domain)
            .copied()
            .unwrap_or(0)
    }

    /// Move `domain`'s generation on and forget the rows the Reflection gate
    /// remembers of it. [`Engine::announce`] calls it for every change of the
    /// domain's base engram rows; a path that writes or clears those rows
    /// without an announce of that domain calls it itself (a removal, the
    /// orphan collector). The number only grows, so an entry filled before
    /// a bump never matches again, however the fills and bumps interleave.
    /// Forget what the Reflection gate remembers of every domain, as a
    /// shared database's entries expire after
    /// [`crate::changes::VISIBILITY_TTL`]: the next gate reads the store.
    #[cfg(any(test, feature = "testing"))]
    pub fn forget_remembered_gates(&self) {
        self.pending_cache.lock().unwrap().clear();
    }

    pub(crate) fn bump_reflection_generation(&self, domain: &str) {
        *self
            .reflection_generations
            .lock()
            .unwrap()
            .entry(domain.to_string())
            .or_default() += 1;
        self.pending_cache.lock().unwrap().remove(domain);
    }

    /// Bump `domain`'s generation once a sync's apply has committed rows,
    /// before anything else runs: the index files' refresh and the overlay
    /// restore ask the Reflection mode, and must not be answered from rows
    /// remembered before the apply. [`Engine::announce_report`] bumps again
    /// afterwards, which costs a refill and also covers its other callers.
    /// Also notes when the sync finished, for [`Engine::last_sync_of`].
    pub(crate) fn bump_after_apply(&self, domain: &str, report: &SyncReport) {
        self.last_synced
            .lock()
            .unwrap()
            .insert(domain.to_string(), time::now().rfc3339());
        if !report.changes.is_empty() {
            self.bump_reflection_generation(domain);
        }
    }

    /// Move the time of the last sync of `old` to `new`, for a rename.
    pub(crate) fn rekey_last_synced(&self, old: &str, new: &str) {
        let mut synced = self.last_synced.lock().unwrap();
        if let Some(at) = synced.remove(old) {
            synced.insert(new.to_string(), at);
        }
    }

    /// Move what the index refresh of `old` remembers to `new`, for a
    /// rename. The memo checks its root on every pass, so a rename that also
    /// moved the folder starts it over by itself.
    pub(crate) fn rekey_index_memo(&self, old: &str, new: &str) {
        let mut memos = self.index_memos.lock().unwrap();
        if let Some(memo) = memos.remove(old) {
            memos.insert(new.to_string(), memo);
        }
    }

    /// The same for the digests of `old`'s files, which know their root too.
    pub(crate) fn rekey_digest_memory(&self, old: &str, new: &str) {
        let mut memories = self.digest_memories.lock().unwrap();
        if let Some(memory) = memories.remove(old) {
            memories.insert(new.to_string(), memory);
        }
    }

    /// The same for the count of `old`'s last walk, but once the
    /// configuration holds `new`: until then a walk that ends can still note
    /// one under `old`, and none after it (`note_walk_count`).
    pub(crate) fn rekey_walk_count(&self, old: &str, new: &str) {
        let mut counts = self.walk_counts.lock().unwrap();
        if let Some(count) = counts.remove(old)
            && counts.get(new).is_none_or(|kept| kept.began <= count.began)
        {
            counts.insert(new.to_string(), count);
        }
    }

    /// The memo and lock of `domain`'s index refresh, made on first use.
    pub(crate) fn index_memo(
        &self,
        domain: &str,
    ) -> Arc<tokio::sync::Mutex<crate::index_files::ListingMemo>> {
        self.index_memos
            .lock()
            .unwrap()
            .entry(domain.to_string())
            .or_default()
            .clone()
    }

    /// The time this engine last finished a sync of `domain`, if it did.
    #[cfg(any(test, feature = "testing"))]
    pub fn last_synced_here(&self, domain: &str) -> Option<String> {
        self.last_synced.lock().unwrap().get(domain).cloned()
    }

    /// When a domain was last synced, for the listing: the newer of the
    /// index's stamp, which only a sync that changed the domain moves, and
    /// the last sync this engine finished.
    pub(crate) fn last_sync_of(&self, domain: &str, stored: Option<&str>) -> Option<String> {
        let seen = self.last_synced.lock().unwrap().get(domain).cloned();
        match (stored, seen) {
            (Some(stored), Some(seen)) => Some(if seen.as_str() > stored {
                seen
            } else {
                stored.to_string()
            }),
            (stored, seen) => seen.or(stored.map(str::to_string)),
        }
    }

    /// How many times a Reflection path has loaded more of a domain's engram
    /// rows than the gate's probe since this engine was built: every file
    /// stamp of the domain (`engram_facts`, which a take-in and the queue
    /// read), or every row under the folder past the first
    /// [`UNDER_REFLECTIONS_PROBE`] (a pending switch with that many
    /// engrams). Before R82 every gate loaded every recorded path of the
    /// domain, which this counted too, so a gate, a page read or a sourced
    /// write on an effective Reflection that moves it is a regression: those
    /// read only the engrams the page cites (`cited_facts`).
    #[cfg(any(test, feature = "testing"))]
    pub fn recorded_path_loads(&self) -> u64 {
        self.recorded_path_loads
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many times a Reflection's pages were loaded with their text to
    /// walk its threads (`Engine::all_threads`) since this engine was built.
    /// Counting open threads needs only the threads files, so the domain
    /// listing that moves it is a regression.
    #[cfg(any(test, feature = "testing"))]
    pub fn reflection_text_loads(&self) -> u64 {
        self.reflection_text_loads
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many reads of page texts the page clocks made since this engine
    /// was built: one per bulk read of a Reflection's texts, one per page
    /// read alone. A poll whose pages did not change does not move it.
    #[cfg(any(test, feature = "testing"))]
    pub fn page_text_reads(&self) -> u64 {
        self.page_text_reads
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many times the due work of a loop on a domain was worked out
    /// (the reflect queue or the evolve sweep a status, a lease take or a
    /// run record counts) since this engine was built. A status asked with
    /// `counts` false does not move it.
    #[cfg(any(test, feature = "testing"))]
    pub fn due_detections(&self) -> u64 {
        self.due_detections
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// What the evolve sweeps of this engine run on the blocking pool, and a
    /// hook into the start of each piece.
    #[cfg(any(test, feature = "testing"))]
    pub fn sweep_watch(&self) -> Arc<SweepWatch> {
        self.sweep_gate.watch()
    }

    /// How many times a caller's visibility was folded since this engine was
    /// built. A call that runs within the visibility memo folds once per
    /// scope, however many rights checks it makes.
    #[cfg(any(test, feature = "testing"))]
    pub fn visibility_folds(&self) -> u64 {
        self.visibility_folds
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the domain's Reflection is in effect.
    pub async fn reflection_effective(&self, domain: &str) -> Result<bool> {
        Ok(self.reflection_mode(domain).await? == crystalline_core::ReflectionMode::Effective)
    }

    /// The teaching refusal for an identifier or a resolved path the
    /// Reflection holds while it is in effect. Asked of the identifier on a
    /// resolve miss, instead of a bare "not found", and of the resolved path
    /// on a hit, never of the identifier before the lookup: an engram moved
    /// out of the folder may keep a custom permalink that still starts with
    /// `reflections/`, and it must stay reachable by it (its path is outside).
    /// The hit check catches a stale row: a file that became a page since the
    /// last sync. While pending, the engrams still there pass. The cheap path
    /// test runs first; only a path under the folder costs the mode.
    pub(crate) async fn refuse_reflection_identifier(
        &self,
        domain: &str,
        identifier: &str,
    ) -> Result<()> {
        let bare = identifier
            .strip_prefix(crystalline_core::address::SCHEME)
            .and_then(|rest| rest.split_once('/').map(|(_, p)| p))
            .unwrap_or(identifier)
            .trim_start_matches("./");
        if !crystalline_core::reflection::is_under_reflections(bare) {
            return Ok(());
        }
        let layout = crystalline_core::DomainLayout::bare(self.reflection_mode(domain).await?);
        if let PathClass::Reflection(_) = layout.classify(bare) {
            return Err(EngineError::Invalid(reflection_reserved_error(bare)));
        }
        Ok(())
    }

    /// What `scope` may do with `domain`'s Reflection. An engine with no
    /// access resolver installed (the stdio stack, every CLI engine) curates
    /// everything, like [`Engine::write_right`] answers `Own`.
    pub async fn reflection_right(
        &self,
        scope: &crate::scope::Scope,
        domain: &str,
    ) -> Result<crate::scope::ReflectionRight> {
        let Some(access) = self.domain_access.get() else {
            return Ok(crate::scope::ReflectionRight::Curate);
        };
        let scope = &self.scope_on(scope, domain);
        access.reflection_right(scope, domain).await.map_err(|e| {
            EngineError::Internal(format!("this domain's membership is unreadable: {e:#}"))
        })
    }

    /// The account whose write list is why `scope` lacks `need` on
    /// `domain`'s Reflection, or `None`. `None` with no resolver
    /// installed, like [`Engine::write_list_refusal`].
    pub async fn reflection_list_refusal(
        &self,
        scope: &crate::scope::Scope,
        domain: &str,
        need: crate::scope::ReflectionRight,
    ) -> Result<Option<String>> {
        let Some(access) = self.domain_access.get() else {
            return Ok(None);
        };
        let scope = &self.scope_on(scope, domain);
        access
            .reflection_list_refuses(scope, domain, need)
            .await
            .map_err(|e| {
                EngineError::Internal(format!("this domain's membership is unreadable: {e:#}"))
            })
    }

    /// The account whose write list keeps `scope` from a step, when the list
    /// is the reason. `needed` is `None` for the write question
    /// ([`crate::scope::DomainAccess::write_list_excludes`]) and `Some(Own)` or
    /// `Some(Manage)` for an owner or manager step
    /// ([`crate::scope::DomainAccess::write_list_refuses`]). `None` when no
    /// resolver is installed (the machine owner), and an unreadable store is an
    /// error, never a permissive default.
    pub async fn write_list_refusal(
        &self,
        scope: &crate::scope::Scope,
        domain: &str,
        needed: Option<crate::scope::DomainRight>,
    ) -> Result<Option<String>> {
        let Some(access) = self.domain_access.get() else {
            return Ok(None);
        };
        let scope = &self.scope_on(scope, domain);
        let answer = match needed {
            None => access.write_list_excludes(scope, domain).await,
            Some(needed) => access.write_list_refuses(scope, domain, needed).await,
        };
        answer.map_err(|e| {
            EngineError::Internal(format!("this domain's membership is unreadable: {e:#}"))
        })
    }

    /// Every domain name a read must answer as though it were not there: the
    /// private domains this caller may not see, plus every domain the index
    /// still holds that nobody has registered here.
    ///
    /// **The two are one rule, which is why they are one set.** A caller naming
    /// a private domain gets what naming a domain nobody registered gets, which
    /// is nothing; this says the same thing about a caller who named no domain
    /// at all. An index row whose domain is unregistered is not a hit, not a
    /// count and not a facet value - it is left in the index (a filter, never a
    /// deletion, so nothing here can lose knowledge) and simply stops being an
    /// answer. That matters because a removal used to leave rows behind
    /// deliberately, and those rows went on outranking the knowledge their owner
    /// still keeps.
    ///
    /// Resolved once per call and threaded inward. Every verb that answers from
    /// the index asks for it here rather than deciding for itself, so a read
    /// added later inherits the screen instead of having to remember it.
    ///
    /// Either half failing propagates rather than resolving to an empty set: a
    /// read that cannot learn what it may answer from refuses, and never widens.
    #[doc(hidden)]
    pub async fn hidden_for(&self, scope: &crate::scope::Scope) -> Result<HashSet<String>> {
        let mut hidden = self.hidden_screens(scope).await?;
        hidden.extend(self.unregistered_domains().await?);
        Ok(hidden)
    }

    /// [`Engine::hidden_for`] without its unregistered half, which is the
    /// only half that reads the index: the domains `scope` may not see and
    /// the ones a connected server shadows.
    pub(crate) async fn hidden_screens(
        &self,
        scope: &crate::scope::Scope,
    ) -> Result<HashSet<String>> {
        let mut hidden = self.hidden_domains(scope).await?.unwrap_or_default();
        hidden.extend(self.shadowed_domains());
        Ok(hidden)
    }

    /// Whether the store is shared with other instances
    /// ([`Store::shares_database`]). Read when the engine is built, or under
    /// the store lock on the first call when something held it then: the
    /// answer is the backend's and never changes.
    pub(crate) async fn store_is_shared(&self) -> bool {
        if let Some(shared) = self.shared_database.get() {
            return *shared;
        }
        let shared = self.store.lock().await.shares_database();
        *self.shared_database.get_or_init(|| shared)
    }

    /// Whether `name` is one of [`Engine::known_domain_names`], the names
    /// [`Engine::unregistered_domains`] never answers. In memory only, and
    /// read through the same two tiers that listing reads.
    pub(crate) fn knows_domain(&self, name: &str) -> bool {
        !self
            .known_domain_names_where(|known| known == name)
            .is_empty()
    }

    /// The domains the index holds that this instance has no registration for.
    ///
    /// Asked of the index on every call rather than cached, so a domain removed
    /// or registered while this engine runs takes effect on the next read rather
    /// than at the next restart. It is one column of a table with a row per
    /// domain ([`ReadStore::domain_names`], deliberately not `domain_stats`, whose
    /// per-domain counts this would pay for and never look at).
    ///
    /// "Registered" is [`Engine::registered_domain_names`], all three tiers
    /// [`Engine::domain_entry`] resolves a name through, so the named and the
    /// unnamed answer agree: a domain a named read would resolve by re-reading
    /// the configuration file is one an unnamed sweep serves.
    ///
    /// The file is only re-read when it can change the answer - when the index
    /// holds a name the snapshot and the overlay do not know - and then once
    /// for the whole call rather than once per name. An installation with no
    /// orphan (every installation, once Part B has collected) pays the cheap
    /// in-memory check and no file read at all.
    ///
    /// [`ReadStore::domain_names`]: crystalline_index::ReadStore::domain_names
    async fn unregistered_domains(&self) -> Result<HashSet<String>> {
        let known: HashSet<String> = self.known_domain_names().into_iter().collect();
        let names = self.reader().domain_names().await?;
        let unknown: HashSet<String> = names
            .into_iter()
            .filter(|name| !known.contains(name))
            .collect();
        if unknown.is_empty() {
            return Ok(unknown);
        }
        let registered = self.registered_domain_names();
        Ok(unknown
            .into_iter()
            .filter(|name| !registered.contains(name))
            .collect())
    }

    /// The private domain names and the ones this caller may not see, from one
    /// read of the visibility records.
    ///
    /// For the one caller that needs both: a domain listing subtracts the
    /// hidden names and then marks each row it kept private or shared. Asking
    /// for the two separately would sweep the same table twice for one answer.
    ///
    /// The privacy half only, unlike [`Engine::hidden_for`], and it needs no
    /// more: the only caller is [`Engine::list_domains`], which builds its rows
    /// from the registrations rather than from the index, so a domain nobody
    /// registered has no row there to keep back in the first place.
    ///
    /// An engine with no resolver installed - a one-shot CLI command, the
    /// embedded stdio stack, a test engine - answers with two empty sets:
    /// there is no accounts database on those, so no domain has ever been made
    /// private through one.
    async fn visibility_for(
        &self,
        scope: &crate::scope::Scope,
    ) -> Result<(HashSet<String>, HashSet<String>)> {
        let Some(access) = self.domain_access.get() else {
            return Ok((
                HashSet::new(),
                crate::read_limit::hidden().unwrap_or_default(),
            ));
        };
        let visibility = self
            .visibility_in(access, scope)
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))?;
        let mut hidden = visibility.hidden.unwrap_or_default();
        // Knowledge `none` on the instance hides every shared domain, as in
        // [`Engine::hidden_domains`].
        if visibility.shared_hidden {
            hidden.extend(
                self.registered_domain_names()
                    .into_iter()
                    .filter(|name| !visibility.private.contains(name)),
            );
        }
        // An unattended request reads less than its rights allow, the same
        // rule [`Engine::hidden_domains`] applies.
        hidden.extend(crate::read_limit::hidden().unwrap_or_default());
        Ok((visibility.private, hidden))
    }

    /// The domain list a scoped store query is given: the caller's own filter
    /// with the screened names subtracted, or - when the caller named none and
    /// something is screened out - every domain the store holds minus those.
    ///
    /// `hidden` is [`Engine::hidden_for`]'s whole answer, so "screened out"
    /// covers both halves of it: a private domain this caller may not see, and
    /// a domain the index holds that nobody registered here. An unnamed sweep
    /// therefore narrows to the registered domains that have rows, which is the
    /// same rule a named read gets from [`Engine::domain_entry_scoped`].
    ///
    /// [`ScopedDomains::AsAsked`] is the answer when there is nothing to screen
    /// out at all: nothing is subtracted, no extra query runs and the store sees
    /// exactly the filter it always saw. That is the ordinary installation - no
    /// private domains and no rows outliving their registration - so the sweep
    /// below is a cost only where something actually has to be kept back.
    ///
    /// [`ScopedDomains::Nothing`] is the case an empty list would silently
    /// widen. A caller that named only screened-out domains has asked for
    /// nothing it may read, and `Some(vec![])` is not that request - the search
    /// verbs drop an empty filter and sweep everything. So it is its own answer,
    /// and the caller returns the empty page a name nobody registered would have
    /// produced.
    async fn scoped_domains(
        &self,
        requested: &[String],
        hidden: &HashSet<String>,
    ) -> Result<ScopedDomains> {
        if hidden.is_empty() {
            return Ok(ScopedDomains::AsAsked);
        }
        if !requested.is_empty() {
            let kept: Vec<String> = requested
                .iter()
                .filter(|name| !hidden.contains(*name))
                .cloned()
                .collect();
            return Ok(if kept.is_empty() {
                ScopedDomains::Nothing
            } else {
                ScopedDomains::Only(kept)
            });
        }
        // The store's own domain list, intersected with what may be served
        // rather than assumed to be servable: every name it returns that this
        // instance has no registration for is already in `hidden`, so the
        // filter below is the whole of the rule. A registered domain with no
        // rows yet is absent from the list, which costs nothing - a domain with
        // no rows has nothing to return to any query this list narrows.
        let names = self.reader().domain_names().await?;
        let visible: Vec<String> = names
            .into_iter()
            .filter(|name| !hidden.contains(name))
            .collect();
        Ok(if visible.is_empty() {
            ScopedDomains::Nothing
        } else {
            ScopedDomains::Only(visible)
        })
    }

    /// The vocabulary in scope for a screened caller: the tags, categories,
    /// types and statuses of everything it may be answered from, and of nothing
    /// else.
    ///
    /// Named, the screened domain reports the empty vocabulary an unregistered
    /// name reports. Unnamed, the sweep cannot be one store query with a filter
    /// laid over its answer, because a [`crystalline_index::Vocabulary`] is
    /// aggregated counts with no domain on them: it is one query per served
    /// domain, merged back into one answer. With nothing screened out - the
    /// ordinary installation - it is the single unfiltered query it always was.
    ///
    /// Shared by [`Engine::vocabulary`], which reports it, and
    /// [`Engine::retag`], which prechecks a rename or a merge against it. Keep
    /// the two on this one seam: a tag the listing says is not there must not
    /// be a tag the merge says exists.
    ///
    /// **Base by design**, which is why every scan here names no actor. The
    /// vocabulary is the agreement a domain has reached, so a word one author
    /// is trying out in a draft is not in it, and a person shown the list is
    /// shown the team's. The one surface that reads an actor's own view is the
    /// sweep's tag-drift rule, through [`DomainView::vocabulary`], because that
    /// finding is about what that one author wrote.
    async fn scoped_vocabulary(
        &self,
        domain: Option<&str>,
        hidden: &HashSet<String>,
    ) -> Result<crystalline_index::Vocabulary> {
        Ok(match (domain, hidden.is_empty()) {
            (_, true) => self.reader().vocabulary(domain, None).await?,
            (Some(domain), false) if hidden.contains(domain) => {
                crystalline_index::Vocabulary::default()
            }
            (Some(domain), false) => self.reader().vocabulary(Some(domain), None).await?,
            (None, false) => {
                let names = match self.scoped_domains(&[], hidden).await? {
                    ScopedDomains::Only(names) => names,
                    // `AsAsked` cannot arrive with something hidden, and
                    // `Nothing` means there is no domain to sweep.
                    _ => Vec::new(),
                };
                let store = self.reader();
                let mut parts = Vec::with_capacity(names.len());
                for name in &names {
                    parts.push(store.vocabulary(Some(name), None).await?);
                }
                crystalline_index::merge_vocabularies(parts)
            }
        })
    }

    /// Turn on shared-database collaboration for this engine by giving it a
    /// stable instance id (the `serve` daemon supplies the persisted one from
    /// `config::read_or_create_instance_id`). With an id set, syncing a file
    /// domain first claims its host lock: acquired domains sync and embed here, a
    /// domain held by another live instance is skipped on a full sync and refused
    /// on a named one and this instance renews its locks on the heartbeat timer.
    /// An empty id (the default) leaves collaboration off.
    /// Tell the engine which index, configuration and state directory are
    /// this machine's own ([`crate::machine_rename_owner`]). The daemon, the
    /// embedded stack and the standalone opener set it: a rename, a name
    /// adoption and the finishing of a rename journal then run only when
    /// the engine opened exactly those, never over an index `--db` or
    /// `--config` named instead. An engine without it compares nothing.
    pub fn with_machine_owner(mut self, owner: Option<crate::rename::RenameOwner>) -> Engine {
        self.machine_owner = owner.map(crate::rename::MachineOwner::Known);
        self
    }

    /// [`Engine::with_machine_owner`] for a production opener, from the
    /// lookup itself ([`crate::machine_rename_owner`]). A lookup that failed
    /// is kept as such, never as "nothing told": a rename is then refused
    /// with the reason, and a name adoption and the finishing of a rename
    /// journal are skipped, until this machine's own index can be named.
    pub fn with_machine_owner_lookup(
        mut self,
        lookup: anyhow::Result<crate::rename::RenameOwner>,
    ) -> Engine {
        self.machine_owner = Some(match lookup {
            Ok(owner) => crate::rename::MachineOwner::Known(owner),
            Err(e) => crate::rename::MachineOwner::Unknown(format!("{e:#}")),
        });
        self
    }

    pub fn with_instance_id(mut self, instance_id: String) -> Engine {
        self.label = instance_id.clone();
        self.instance_id = instance_id;
        self
    }

    /// Name this instance for people: the label its host locks record, so
    /// another instance's refusal, `crystalline status` and the Reflection
    /// status show it instead of the id ([`GlobalConfig::instance_name`]).
    /// Call it after [`Engine::with_instance_id`]; `None` keeps the id.
    ///
    /// [`GlobalConfig::instance_name`]: crystalline_core::config::GlobalConfig::instance_name
    pub fn with_instance_label(mut self, name: Option<String>) -> Engine {
        if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
            self.label = name;
        }
        self
    }

    /// [`Engine::with_instance_id`] for a one-shot command on a shared
    /// database: it claims each file domain before a walk as this machine,
    /// the id this machine's daemon uses, walks under the host-move rules
    /// and gives back after the walk every lock it claimed. A lock this
    /// machine's daemon (or another command here) held live is handed back
    /// to that claim rather than deleted. It sends no heartbeat, so it holds
    /// nothing past a walk, and it never claims a domain to serve its
    /// Reflection.
    pub fn with_one_shot_instance_id(mut self, instance_id: String) -> Engine {
        self = self.with_instance_id(instance_id);
        self.one_shot = true;
        self
    }

    /// Whether this engine is a one-shot command on a shared database
    /// ([`Engine::with_one_shot_instance_id`]): the one place that decides
    /// both that it gives its locks back after each walk and that it serves
    /// no Reflection it would have to claim for.
    pub(super) fn is_one_shot(&self) -> bool {
        self.one_shot
    }

    /// Give back the host locks this engine took for its walks, when it is
    /// a one-shot command ([`Engine::with_one_shot_instance_id`]); nothing
    /// otherwise. Each goes back through its lease
    /// ([`crystalline_index::give_back`]), so a lock a later claim under the
    /// same id took (this machine's daemon, another command) stays where it
    /// is. Best effort: a lock left behind goes stale.
    pub(super) async fn release_taken_hosts(&self) {
        if !self.is_one_shot() {
            return;
        }
        let taken: Vec<String> = self.taken.lock().unwrap().drain().collect();
        if taken.is_empty() {
            return;
        }
        let store = self.store.lock().await;
        for name in taken {
            let id = self.hosted.write().unwrap().remove(&name);
            let lease = self.leases.lock().unwrap().remove(&name);
            let id = match id {
                Some(id) => Some(id),
                None => store.domain_id(&name).await.ok().flatten(),
            };
            if let (Some(id), Some(lease)) = (id, lease)
                && let Err(e) =
                    crystalline_index::give_back(&*store, id, &self.instance_id, &lease).await
            {
                tracing::debug!("could not give back the host lock of '{name}': {e}");
            }
        }
    }

    /// Install the channel the daemon's watcher listens on for domains
    /// discovered after startup. Only wired by `run_serve`.
    pub fn with_watch_channel(
        mut self,
        tx: tokio::sync::mpsc::UnboundedSender<WatchEvent>,
    ) -> Engine {
        self.watch_tx = Some(tx);
        self
    }

    /// Wires the channel a background embed worker listens on. When present,
    /// long-running verbs schedule embedding there instead of embedding
    /// inline, so a connect request returns without waiting on the model.
    pub fn with_embed_channel(mut self, tx: tokio::sync::mpsc::UnboundedSender<()>) -> Engine {
        self.embed_tx = Some(tx);
        self
    }

    /// Wire the contradiction worker's channel. The daemon's builder does
    /// this; nothing else scores.
    pub fn with_contradiction_channel(
        mut self,
        tx: tokio::sync::mpsc::UnboundedSender<()>,
    ) -> Engine {
        self.contradiction_tx = Some(tx);
        self
    }

    /// Replace how the NLI scorer is built, for tests: a stub, a counting
    /// loader or a failing one, so no test downloads a model.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_scorer_loader(mut self, loader: ScorerLoader) -> Engine {
        self.scorer_loader = loader;
        self
    }

    /// Set the read-only mode. In read-only mode the four content-mutating
    /// methods refuse with `EngineError::ReadOnly`; every read path and all
    /// index maintenance (sync, reindex, embedding) run unchanged.
    pub fn with_read_only(mut self, read_only: bool) -> Engine {
        self.read_only = read_only;
        self
    }

    /// Whether this engine serves the content API read-only.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Pin the effective `auth.mcp` to the value the daemon starts with,
    /// resolved once from the address its HTTP endpoint binds
    /// ([`crystalline_core::config::McpAuth::resolve`]). The HTTP MCP door
    /// reads it once, when it is built, and the open tier, the agent checks,
    /// OAuth and the ctl route must answer as that door does: a `config set
    /// auth.mcp` on a running daemon changes the file and applies at the next
    /// start, for every reader at once.
    pub fn with_auth_mcp_pinned(mut self, auth_mcp: crystalline_core::config::McpAuth) -> Engine {
        self.auth_mcp_pinned = Some(auth_mcp);
        self
    }

    /// Install the environment overlay and recompute the effective config from
    /// the file config plus this overlay. The daemon and the standalone loader
    /// call this with the overlay parsed at startup; every existing call site
    /// leaves the default empty overlay in place, so file and effective stay
    /// identical there.
    ///
    /// **The `skills.serve` snapshot is retaken here, and that is load
    /// bearing.** The overlay arrives through this builder *after*
    /// [`Engine::new`] has run (the daemon and `build_embedded` both spell
    /// `Engine::new(store, loaded.file, ...).with_env_overlay(loaded.overlay)`,
    /// passing the **file** config to the constructor), so a snapshot taken
    /// only in the constructor would miss `CRYSTALLINE_SKILLS_SERVE` and serve
    /// the wrong answer to exactly the deployments that set it. Both builders
    /// take `self` by value and the engine is then shared behind an `Arc`, so
    /// the value is still frozen for the engine's lifetime.
    pub fn with_env_overlay(mut self, overlay: EnvOverlay) -> Engine {
        self.overlay = overlay;
        self.retake_effective();
        self
    }

    /// Persist the configuration through `persisted` instead of the config
    /// file this engine was started with. For a
    /// [`crate::persisted::PersistedConfig::Document`], the configuration this
    /// engine was built with is the document and `base` is the parsed
    /// read-only `config.yaml` under it (`None` when there is no file); the
    /// effective configuration is recomputed over both. Reads nothing: the
    /// caller hands over what it already read. Like
    /// [`Engine::with_env_overlay`], it retakes the `skills.serve` snapshot,
    /// so the two builders may come in either order.
    pub fn with_persisted(
        mut self,
        persisted: crate::persisted::PersistedConfig,
        base: Option<GlobalConfig>,
    ) -> Result<Engine> {
        self.config_base = match &persisted {
            crate::persisted::PersistedConfig::File(_) => None,
            crate::persisted::PersistedConfig::Document { .. } => Some(base.unwrap_or_default()),
        };
        self.persisted = Some(persisted);
        let effective = self.effective_of(&self.file_config.read().unwrap())?;
        self.skills_serve = effective.skills_serve();
        take_acceleration(&effective);
        *self.config.write().unwrap() = effective;
        Ok(self)
    }

    /// Recompute the effective configuration and the `skills.serve` snapshot
    /// from `file_config`, for a builder that changed a layer under it. A
    /// document that no longer merges with its base cannot happen here
    /// ([`Engine::with_persisted`] merged the same two); should it, the
    /// configuration without the base is used and the error logged.
    fn retake_effective(&mut self) {
        let file = self.file_config.read().unwrap().clone();
        let effective = self.effective_of(&file).unwrap_or_else(|e| {
            tracing::error!("{e}");
            self.overlay.apply(&file)
        });
        self.skills_serve = effective.skills_serve();
        take_acceleration(&effective);
        *self.config.write().unwrap() = effective;
    }

    /// Inject a fixed provider for every origin operation (`origin_add`,
    /// `origin_update`, `origin_status`), bypassing the production
    /// per-operation `GitHubProvider` build from config and the token store.
    /// Test-only: production code always leaves this unset so the provider is
    /// built from the cached GitHub token (read from the keychain at most once
    /// per process, see `Engine::github_credential`) and a new `connect` is
    /// still picked up without a restart.
    pub fn with_origin_provider(mut self, provider: Arc<dyn Provider>) -> Engine {
        self.origin_provider_override = Some(provider);
        self
    }

    /// Mark a domain's Reflection for its backup commit. Cheap and silent: a
    /// domain that is not a home with an origin simply never becomes due in
    /// the tick.
    pub fn mark_reflection_dirty(
        &self,
        domain: &str,
        cause: crate::reflection_backup::BackupCause,
    ) {
        self.backup_marks
            .mark(domain, cause, std::time::Instant::now());
    }

    /// The domains with a Reflection backup marked, due or not, and the
    /// marks forgotten. Test-only: lets a test see what an apply marked.
    #[cfg(any(test, feature = "testing"))]
    pub fn take_reflection_backup_marks(&self) -> Vec<String> {
        let later = std::time::Instant::now() + std::time::Duration::from_secs(3600);
        let marked = self.backup_marks.due_domains(later);
        for domain in &marked {
            self.backup_marks.clear(domain);
        }
        marked
    }

    /// The pages of `domain` its last backup held back, sorted: each cites
    /// a domain fewer people may read than `domain` (a `source_too_wide`
    /// item in the queue) or, under `reflection.backup_sources: hold_back`,
    /// one the readers of its repository may not read (no queue item: the
    /// page is fine here), so it stays off the backup branch, whose head
    /// loses the copy it had, until a curator settles it or the setting
    /// changes. Empty when nothing was held back or no backup ran.
    pub fn reflection_backup_held_back(&self, domain: &str) -> Vec<String> {
        self.backup_held
            .lock()
            .expect("backup held")
            .get(domain)
            .cloned()
            .unwrap_or_default()
    }

    /// Mark every domain whose Reflection is switched on, once, when the
    /// daemon starts: the marks live in memory, so a change made before a
    /// restart (or while GitHub collaboration was off) is backed up without
    /// waiting for the next change. A domain that is not a home here loses
    /// the mark in the first tick, with no forge call.
    pub fn mark_every_reflection_for_backup(&self) {
        for domain in self.registered_domain_entries().keys() {
            if self.reflection_switch(domain) != crystalline_core::ReflectionSwitch::Off {
                self.mark_reflection_dirty(domain, crate::reflection_backup::BackupCause::Settled);
            }
        }
    }

    /// One backup pass: every marked domain that is due and is this
    /// instance's home Reflection is committed to its backup branch with the
    /// instance's own credential. A domain that is not such a home here (a
    /// local Reflection, one without an origin, a read-only domain) loses its
    /// mark and makes no forge call. Like the origin poller, the pass does
    /// nothing and keeps the marks while GitHub collaboration is off, while
    /// the shared rate-limit pause runs, and while no GitHub connection is
    /// on file (a debug line says so at most once an hour). A rate limit
    /// starts the shared pause and ends the pass. Any other failure keeps
    /// the mark and waits a minute, twice as long after each further failure
    /// in a row (up to an hour); it is logged at warn when the domain starts
    /// failing, once an hour while it lasts and at info when it recovers.
    pub async fn reflection_backup_tick(
        &self,
        now: std::time::Instant,
    ) -> Vec<(
        String,
        std::result::Result<crystalline_remote::reflections_backup::BackupOutcome, String>,
    )> {
        use crystalline_remote::RemoteError;
        use crystalline_remote::reflections_backup::BackupOutcome;
        let mut out = Vec::new();
        if !self.config.read().unwrap().github_enabled() {
            return out;
        }
        let wall_now = time::now();
        if self
            .origin_poller
            .rate_limited_until()
            .is_some_and(|until| wall_now < until)
        {
            return out;
        }
        let due = self.backup_marks.due_domains(now);
        if due.is_empty() {
            return out;
        }
        let provider = match self.resolve_origin_provider() {
            Ok(provider) => provider,
            Err(e) => {
                if self.backup_marks.should_log_waiting(now) {
                    match e {
                        EngineError::Remote(RemoteError::NotConnected) => tracing::debug!(
                            "reflection backup: no GitHub connection yet; waiting for connect"
                        ),
                        e => tracing::warn!(
                            "reflection backup: the GitHub connection cannot be read, waiting: {e}"
                        ),
                    }
                }
                return out;
            }
        };
        for domain in due {
            // The repository takes no push while it is archived. The mark
            // stays, so the backup goes out once it is unarchived.
            if let Some(repo) = self.github_archived_repo(&domain) {
                if self
                    .backup_archived_logged
                    .lock()
                    .expect("backup archived")
                    .insert(domain.clone())
                {
                    tracing::info!(
                        "reflection backup: skipping {domain}, its GitHub repository {repo} is archived"
                    );
                }
                continue;
            }
            // An admin decides first what happens to the branch. The mark
            // stays, so the backup goes out after that.
            if self
                .origin_state_dir(&domain)
                .is_ok_and(|dir| self.reflection_backup_waits(&dir))
            {
                continue;
            }
            if !self.backs_up_reflection_here(&domain).await {
                self.backup_marks.clear(&domain);
                self.backup_failures.forget(&domain);
                continue;
            }
            // A page that cites a domain fewer people may read than this one
            // is held back with its threads and the files only
            // it links: the branch is read by the repository's people, not
            // by this domain's readers.
            let mut held_pages: Vec<String> = Vec::new();
            let mut sent_under_full: Vec<String> = Vec::new();
            // The backup writes its own WARN while a domain fails, with
            // GitHub's answer in it, so each answer is logged at DEBUG.
            let attempt: Result<crystalline_remote::reflections_backup::BackupOutcome> =
                crystalline_remote::github::answers_logged_quietly(async {
                // Never a backup before the restore question is settled.
                self.restore_before_backup(&domain, provider.as_ref()).await?;
                // Never beside a takeover, which replaces the folder and the
                // state this works from. One that waits now marks the domain
                // again when it is done.
                let lock = self.origin_lock(&domain);
                let _origin = lock.lock().await;
                let (spec, root, state_dir) = self.origin_spec_for_domain(&domain)?;
                if crystalline_remote::reflections_restore::is_pending(&state_dir)
                    || self.reflection_backup_waits(&state_dir)
                {
                    return Ok(BackupOutcome::NothingToBackUp);
                }
                // Decided from the bytes that go out as well as from the
                // index: a file edited on disk before the index read it is
                // held back too.
                // The editors are read before the pages, so every note this
                // backup takes away is one whose text it carries.
                let noted = self.backup_editors(&domain);
                let files = crystalline_remote::reflections_backup::collect_backup(&spec, &root)?;
                let carried: BTreeSet<String> = files
                    .keys()
                    .filter_map(|path| {
                        crystalline_remote::reflections_backup::reflection_path(&spec, path)
                    })
                    .map(str::to_string)
                    .collect();
                let noted = self.locate_backup_editors(&domain, noted, &carried);
                let held;
                (held_pages, held) = self.held_from_backup(&domain, &spec, &files).await?;
                // What `refuse` would hold back and `full` sends: said once
                // per page below, so an operator sees what reached the
                // repository (pages held back under 0.35 go out after an
                // upgrade). A failed check never stops the backup.
                sent_under_full = self
                    .sent_only_under_full(&domain, &spec, &files, &held_pages)
                    .await
                    .unwrap_or_else(|e| {
                        tracing::debug!(domain = %domain, "reflection backup: the full check failed: {e}");
                        Vec::new()
                    });
                let message = self
                    .backup_message(&domain, &spec, &state_dir, &files, &held, &noted)
                    .await;
                let outcome = crystalline_remote::reflections_backup::backup_collected(
                    provider.as_ref(),
                    &spec,
                    &state_dir,
                    &message,
                    files,
                    &held,
                    // After a takeover the old server may still write there.
                    crystalline_remote::reflections_takeover::exists(&state_dir),
                )
                .await?;
                match &outcome {
                    BackupOutcome::HeadMoved { head } => {
                        self.hold_reflection_backup(&domain, &state_dir, head)?;
                    }
                    // An error above keeps the notes, also when the commit
                    // landed and only its answer was lost: the next change of
                    // such a page can name the same person once more.
                    //
                    // The branch holds the pages as they are, also when there
                    // was nothing to commit: a note kept for a page written
                    // back to its old text would name the person on a later
                    // change somebody made by hand.
                    BackupOutcome::Committed { .. } | BackupOutcome::NothingToBackUp => {
                        self.drop_backed_up_editors(&domain, &noted, &held, &carried);
                    }
                }
                Ok(outcome)
            })
            .await;
            let mut paused = false;
            match &attempt {
                // Not backed up: the domain keeps its mark.
                Ok(BackupOutcome::HeadMoved { .. }) => {}
                Ok(_) => {
                    self.backup_failures.succeeded(&domain);
                    self.backup_marks.clear_if_unchanged(&domain, now);
                    for page in sent_under_full {
                        let new = self
                            .backup_full_logged
                            .lock()
                            .expect("backup full logged")
                            .insert((domain.clone(), page.clone()));
                        if new {
                            tracing::warn!(
                                domain = %domain,
                                page = %page,
                                "reflection backup: sent {page} of {domain} to the backup branch although it cites a domain some reader of its GitHub repository may not read, because reflection.backup_sources is full; set it to hold_back or refuse to keep such pages off the branch (its history keeps what was sent)"
                            );
                        }
                    }
                    let before = self
                        .backup_held
                        .lock()
                        .expect("backup held")
                        .insert(domain.clone(), held_pages.clone())
                        .unwrap_or_default();
                    if !held_pages.is_empty() {
                        self.backup_marks.hold(&domain, now);
                        if before != held_pages {
                            tracing::warn!(
                                domain = %domain,
                                "reflection backup: held back {}: each cites a domain fewer people may read than the page or its repository (see reflection.backup_sources), or cannot be read in full and may hide such a source; they go out once a curator settles the sources or corrects the file, or the setting lets them",
                                held_pages.join(", ")
                            );
                        }
                    }
                }
                Err(EngineError::Remote(RemoteError::RateLimited { reset, .. })) => {
                    // GitHub limits the token, not the repository: every
                    // domain waits, the origin poller's pulls included.
                    let until = reset.unwrap_or_else(|| wall_now + time::hours(1));
                    tracing::warn!(
                        "reflection backup: GitHub is rate limiting this machine; pausing until {}",
                        until.display_utc()
                    );
                    self.origin_poller.set_rate_limited_until(Some(until));
                    self.backup_marks.failed(&domain, now);
                    paused = true;
                }
                Err(e) => {
                    // Retried with a growing wait; logged at WARN when the
                    // domain starts failing and once an hour while it lasts.
                    self.backup_marks.failed(&domain, now);
                    self.backup_failures
                        .failed(&domain, &crate::failure_watch::job_error(e), now);
                }
            }
            out.push((domain, attempt.map_err(|e| e.to_string())));
            if paused {
                break;
            }
        }
        out
    }

    /// What the source rules hold back from a backup of `files`: the pages, and
    /// every file that stays off the branch with them (their threads and the
    /// files only they link), by their paths below the Reflection folder.
    async fn held_from_backup(
        &self,
        domain: &str,
        spec: &OriginSpec,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<(Vec<String>, BTreeSet<String>)> {
        let mut pages: BTreeSet<String> = self.too_wide_pages(domain).await?.into_iter().collect();
        pages.extend(self.too_wide_in_files(domain, spec, files).await?);
        let pages: Vec<String> = pages.into_iter().collect();
        let assets = self.held_assets(domain, &pages, spec, files).await?;
        let held = pages
            .iter()
            .flat_map(|page| {
                // The baselines never go out at all
                // (`reflections_backup::collect_backup`).
                [
                    page.clone(),
                    crystalline_core::reflection::threads_path(page),
                ]
            })
            .chain(assets)
            .collect();
        Ok((pages, held))
    }

    /// Whether this instance backs up `domain`'s Reflection: it is its home
    /// here ([`Engine::reflection_home_here`]) and the domain is connected to
    /// a repository. A Reflection never goes to a repository its domain is
    /// not connected to. With an origin the home is always `Here`, never
    /// `Local`.
    async fn backs_up_reflection_here(&self, domain: &str) -> bool {
        self.domain_entry(domain)
            .is_ok_and(|entry| entry.origin.is_some())
            && self.reflection_home_here(domain).await
    }

    /// Whether this instance is `domain`'s Reflection home: the Reflection
    /// is in effect here (`On`, at home `Here` or `Local`), the domain is not
    /// read-only, and on a shared database this instance still holds the
    /// domain's host lock and no host move of the domain is unresolved. The
    /// instance that may run the reflect loop and send its triggers.
    pub(crate) async fn reflection_home_here(&self, domain: &str) -> bool {
        matches!(
            self.reflection_state(domain).await,
            Ok(crystalline_core::reflection::ReflectionState::On {
                home: crystalline_core::reflection::ReflectionHome::Here
                    | crystalline_core::reflection::ReflectionHome::Local
            })
        ) && !self.writes_refused(domain).await
            // A takeover stops the old host's backup at once, not at its
            // next heartbeat.
            && matches!(self.confirm_reflection_host(domain).await, Ok(None))
            // A new host whose disk lacks pages the previous host wrote would
            // push a folder without them, and the backup branch is one way to
            // get them back: it waits until the move is resolved.
            && !self.host_move_unresolved(domain).await
    }

    /// Whether `domain` carries an unresolved host move on a shared
    /// database (Task 50): its rows may name files only the previous host's
    /// disk has. A move that could not be read counts as unresolved, so
    /// what waits on it waits for the next try.
    pub(crate) async fn host_move_unresolved(&self, domain: &str) -> bool {
        if !self.store_is_shared().await {
            return false;
        }
        let reader = self.reader();
        match reader.domain_id(domain).await {
            Ok(Some(id)) => !matches!(reader.host_move(id).await, Ok(None)),
            Ok(None) => false,
            Err(_) => true,
        }
    }

    /// Refuse a write that would create `row`'s file on this disk while the
    /// row is kept for the previous host of an unresolved host move (Task
    /// 50): the file exists only on that host's disk, and the write would
    /// replace the only shared copy of it. The caller holds the path's file
    /// lock and has seen the file missing here. Turso, and a domain with no
    /// mark, answer at once.
    pub(crate) async fn refuse_only_elsewhere(
        &self,
        domain: &str,
        domain_id: DomainId,
        row: ElsewhereRow<'_>,
    ) -> Result<()> {
        let store = self.store.lock().await;
        if !store.shares_database() {
            return Ok(());
        }
        let Some(mark) = store.host_move(domain_id).await? else {
            return Ok(());
        };
        let (path, kept) = match row {
            ElsewhereRow::Page(path) => {
                (path, store.get_reflection(domain_id, path).await?.is_some())
            }
            ElsewhereRow::Engram(path) => {
                (path, store.engram_content(domain_id, path).await?.is_some())
            }
            ElsewhereRow::Asset(table, path) => (
                path,
                store.get_asset(table, domain_id, path).await?.is_some(),
            ),
        };
        if !kept {
            return Ok(());
        }
        // Not only a previous host's file: a row this host wrote after the
        // move, whose file somebody then deleted by hand, is refused too.
        // The walk cannot tell the two apart while the move is open; the
        // remedy the sentence names (copy the folder over, or
        // `--accept-disk`) resolves both, so the refusal stays on the safe
        // side.
        let host = mark
            .only_elsewhere
            .previous_host
            .as_deref()
            .unwrap_or("another instance");
        Err(EngineError::Conflict(format!(
            "'{path}' exists only on {host}{ONLY_ELSEWHERE}{domain} --accept-disk"
        )))
    }

    /// The GitHub login the injected provider acts as, for tests that need a
    /// share to record an author (see
    /// [`crystalline_remote::state::Proposal::author_login`]). Test-only, and
    /// only meaningful beside [`Engine::with_origin_provider`]: a mock has no
    /// credential for `Engine::resolve_share_provider` to read a login off,
    /// so the login it would have carried is supplied here. Leaving it unset
    /// keeps the injected provider's original behaviour - a write that names
    /// nobody.
    pub fn with_origin_provider_login(mut self, login: impl Into<String>) -> Engine {
        self.origin_provider_override_login = Some(login.into());
        self
    }

    /// Override the base directory per-domain origin state is read and
    /// written under, in place of the real
    /// `crystalline_core::config::origin_state_dir`. Test-only: lets origin
    /// tests use a tempdir instead of touching the real machine's state
    /// directory.
    pub fn with_origins_dir(mut self, dir: PathBuf) -> Engine {
        self.origins_dir_override = Some(dir);
        self
    }

    /// Override the state directory the overlay journal lives under, in place
    /// of the real `crystalline_core::config::state_dir`. Test-only, and the
    /// one override a test cannot do without if it reaches a removal path:
    /// [`crate::overlay_journal::journal_remove_domain`] removes a folder tree,
    /// and without this it would remove one under the developer's own state
    /// directory.
    pub fn with_state_dir(mut self, dir: PathBuf) -> Engine {
        self.state_dir_override = Some(dir);
        self
    }

    /// Count every read this engine sends to its reader, by the name of the
    /// store method. The answers stay the reader's own.
    // Not in this crate's own unit tests (`cfg(test)`): the counting reader is
    // behind the `testing` feature of crystalline-index.
    #[cfg(feature = "testing")]
    pub fn with_counted_reads(
        mut self,
    ) -> (Engine, Arc<crystalline_index::reader::CountingReader>) {
        let counted = Arc::new(crystalline_index::reader::CountingReader::new(self.reader));
        self.reader = counted.clone();
        (self, counted)
    }

    /// Inject a fake [`ConnectAuth`] for the `configure` tool's connect
    /// actions, bypassing the real device flow and token validation.
    /// Test-only: production code always leaves this at the default
    /// `RealConnectAuth`.
    pub fn with_connect_auth(mut self, auth: Arc<dyn ConnectAuth>) -> Engine {
        self.connect_auth = auth;
        self
    }

    /// Answer the GitHub App store read with `lookup` instead of the keychain
    /// and the file. Test-only: lets a test stage a keychain read that fails
    /// and one that later succeeds, which the real keychain cannot be made
    /// to do on demand.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_app_store_lookup(mut self, lookup: github_app::AppLookupFn) -> Engine {
        self.app_store_lookup = Some(lookup);
        self
    }

    /// Read `clock` instead of the system clock for how long a failed App
    /// keychain read is remembered. Test-only: lets a test step past the
    /// minute instead of waiting for it.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_app_clock(mut self, clock: github_app::AppClock) -> Engine {
        self.app_clock = clock;
        self
    }

    /// Read `clock` instead of the system clock for the age of a GitHub
    /// web-flow link in flight (see [`Engine::link_clock_now`]). Test-only:
    /// lets a test step past the ten minutes a state lives instead of
    /// waiting for them.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_link_clock(mut self, clock: github_app::AppClock) -> Engine {
        self.link_clock = clock;
        self
    }

    /// The moment a GitHub web-flow link in flight is measured against: when
    /// it started and whether its state has expired. The system clock
    /// outside tests.
    pub fn link_clock_now(&self) -> Instant {
        (self.link_clock)()
    }

    /// Force the GitHub token store to a plain file under `dir`, never the
    /// real OS keychain. Test-only: a connect or configure test must never
    /// read, write or prompt for the developer's actual credential store.
    pub fn with_token_store_dir(mut self, dir: PathBuf) -> Engine {
        self.token_store_dir_override = Some(dir);
        self
    }

    /// The shared store handle, for the daemon's watcher and embed loop.
    pub fn store(&self) -> Arc<StoreLock<dyn Store>> {
        self.store.clone()
    }

    /// The store for reads that need no writer guard: a read connection of
    /// the store's own when it opened some, else the writer under its lock.
    ///
    /// Only for a read whose answer decides no write under the same guard.
    /// Code between `begin()` and `commit()` reads through the writer it
    /// holds; a debug build panics when the task that opened a write
    /// transaction asks for a reader before it ends it.
    #[track_caller]
    pub fn reader(&self) -> &dyn ReadStore {
        crystalline_index::reader::txn::assert_none_open();
        &*self.reader
    }

    /// The active embedding provider, if one has been installed.
    pub fn provider(&self) -> Option<Arc<dyn EmbeddingProvider>> {
        self.provider.read().unwrap().clone()
    }

    /// Install (or replace) the embedding provider. Used by the daemon after it
    /// builds the provider in the background.
    pub fn set_provider(&self, provider: Arc<dyn EmbeddingProvider>) {
        let provider = MeasuredProvider::around(provider, &self.provider_name);
        *self.provider.write().unwrap() = Some(provider);
    }

    /// A snapshot of the registered config as of now, reflecting any
    /// `configure` set or unset applied since construction.
    pub fn config(&self) -> GlobalConfig {
        self.config.read().unwrap().clone()
    }

    /// Whether team collaboration is enabled, read fresh under the config guard
    /// without cloning the whole config. `config()` stays for callers that need
    /// a full snapshot.
    pub fn github_enabled(&self) -> bool {
        self.config.read().unwrap().github_enabled()
    }

    /// `update.check` and `update.min_age_hours`, read the same cheap way as
    /// [`Engine::github_enabled`]: the instance probe asks them for every
    /// admin, so it must not clone the whole config to get at two keys.
    pub fn update_settings(&self) -> (bool, u32) {
        let config = self.config.read().unwrap();
        (config.update_check_enabled(), config.update_min_age_hours())
    }

    /// Whether the MCP endpoint authenticates (`auth.mcp`), read the same cheap
    /// way as [`Engine::github_enabled`]. This is the setting that creates the
    /// legacy open tier, and a write gate reads it once per write, so it must
    /// not clone the whole config to get at one bool.
    ///
    /// A daemon pins the value it started with ([`Engine::with_auth_mcp_pinned`]),
    /// so a runtime change waits for the restart, as the door does. An engine
    /// with no pin reads the live config.
    pub fn auth_mcp(&self) -> bool {
        match &self.auth_mcp_pinned {
            Some(pinned) => pinned.on,
            None => self.config.read().unwrap().auth_mcp_configured().on,
        }
    }

    /// The effective `auth.mcp` in full: the value, whether it was set, and
    /// the address it was resolved from. The pinned value on a daemon, the
    /// configured address's answer on an engine with no door.
    pub fn auth_mcp_state(&self) -> crystalline_core::config::McpAuth {
        match &self.auth_mcp_pinned {
            Some(pinned) => pinned.clone(),
            None => self.config.read().unwrap().auth_mcp_configured(),
        }
    }

    /// Whether OAuth is served for MCP clients: `auth.oauth` when set, else
    /// the effective [`Engine::auth_mcp`] where the UI is served. Every
    /// reader of "is OAuth on" on a daemon asks this, so the gate, the
    /// well-known documents, the OAuth server and the REST auth settings
    /// give one answer.
    pub fn auth_oauth(&self) -> bool {
        let config = self.config.read().unwrap();
        match &self.auth_mcp_pinned {
            Some(pinned) => pinned.oauth(&config),
            None => config.auth_mcp_configured().oauth(&config),
        }
    }

    /// Whose GitHub identity a share on this instance runs as, read live:
    /// `instance` (one credential does everything) or `personal` (the acting
    /// identity's own). [`Engine::share_identity_effective`] says why.
    ///
    /// Public because it is a fact about the instance that surfaces branch on
    /// before they ever reach a credential - the REST share routes pick their
    /// role gate with it (an admin-only instance credential, versus a personal
    /// one that carries its own accountability), and Fluid renders a different
    /// share dialog.
    pub fn share_identity_mode(&self) -> ShareIdentityMode {
        self.share_identity_effective().mode
    }

    /// The open `subscriptions/listen` streams a moved tool list is announced
    /// on. Shared rather than per-handler on purpose - see
    /// [`crate::subscribers`] for why the streamable-HTTP transport forces the
    /// registry down to the engine.
    pub fn list_subscribers(&self) -> &Arc<crate::subscribers::ListSubscribers> {
        &self.list_subscribers
    }

    /// The change bus every `GET /api/v1/events` subscriber listens on.
    pub fn changes(&self) -> &crate::changes::ChangeBus {
        &self.changes
    }

    /// Announce one committed change. Never awaits, never blocks, never
    /// fails: called after the store call returned and with the store lock
    /// released (a verb's own per-path write lock may still be held; the
    /// bus takes only its own short mutex), at every place a change lands in
    /// the store and nowhere else.
    pub(crate) fn announce(&self, change: Change) -> Option<crate::changes::EventId> {
        // The rows the Reflection gate remembers go stale first, before any
        // subscriber hears of the change (R83). A draft is no base row.
        match &change {
            Change::Engram(engram) if engram.draft_of.is_none() => {
                self.bump_reflection_generation(&engram.domain)
            }
            Change::Domain(changed) => self.bump_reflection_generation(&changed.domain),
            Change::Engram(_) | Change::Reflection(_) => {}
        }
        // A change that can move a skill list is looked at by the skill
        // watch (`Engine::watch_skill_changes`), off this writer's locks.
        if !matches!(change, Change::Reflection(_)) {
            self.list_subscribers.note_change(&change);
        }
        let id = self.changes.announce(change);
        if let Some(id) = id {
            tracing::trace!(%id, "announced a change");
        }
        id
    }

    /// Announce what a sync report says it moved: each path as an `engram`
    /// event at or below `COLLAPSE_THRESHOLD`, one `domain` event above it,
    /// and the Reflection's paths the same way on their own count (see
    /// [`Engine::announce_reflection_report`]). A generated listing is
    /// dropped before it is counted, so a regeneration by
    /// `refresh_index_files` that the watcher then sees announces nothing.
    /// Answers whether a `threads` event went out, i.e. a threads file
    /// changed that was not the echo of an engine write.
    pub(crate) fn announce_report(
        &self,
        name: &str,
        report: &SyncReport,
        actor: Option<&str>,
    ) -> bool {
        self.announce_engram_report(name, report, actor);
        self.announce_reflection_report(name, report, actor)
    }

    /// The `engram` half of [`Engine::announce_report`].
    fn announce_engram_report(&self, name: &str, report: &SyncReport, actor: Option<&str>) {
        // A generated listing's row is a row too, though no event names it.
        if !report.changes.is_empty() {
            self.bump_reflection_generation(name);
        }
        let changes: Vec<&PathChange> = report
            .changes
            .iter()
            .filter(|change| !crystalline_core::is_reserved_path(&change.path))
            .collect();
        if changes.is_empty() {
            return;
        }
        if changes.len() > crate::changes::COLLAPSE_THRESHOLD {
            self.announce_domain(name, actor, None);
            return;
        }
        for change in changes {
            let permalink = change
                .permalink
                .clone()
                .unwrap_or_else(|| crystalline_core::path_permalink(&change.path));
            let from = change.from.as_ref().map(|path| MovedFrom {
                path: path.clone(),
                permalink: change
                    .from_permalink
                    .clone()
                    .unwrap_or_else(|| crystalline_core::path_permalink(path)),
            });
            self.announce(Change::Engram(EngramChanged {
                domain: name.to_string(),
                permalink,
                path: change.path.clone(),
                kind: change.kind.into(),
                from,
                checksum: change.checksum.clone(),
                actor: actor.map(str::to_string),
                draft_of: None,
                audience: None,
            }));
        }
    }

    /// The `reflection` half of [`Engine::announce_report`]: what a sync
    /// found changed in the Reflection on disk (a plain editor, another
    /// process, a pull), one event per path and kind, or one `changed` event
    /// with an empty path above `COLLAPSE_THRESHOLD`. The events go out as
    /// the engine's own do, so the route lets through exactly the sessions
    /// that may read this Reflection. A threads file the engine just wrote
    /// comes back here through the watcher with the checksum the engine
    /// announced, and the bus drops it.
    fn announce_reflection_report(
        &self,
        name: &str,
        report: &SyncReport,
        actor: Option<&str>,
    ) -> bool {
        let mut found: Vec<crystalline_index::ReflectionPathChange> =
            report.reflection_changes.clone();
        match &report.reflection_walk {
            // A complete walk: the threads files whose checksum moved since
            // the last walk or engine write.
            Some(walk) => match self.walk_threads_changes(name, walk) {
                WalkThreads::Changed(threads) => found.extend(threads),
                // The switch just came on (or is off): `switched` says it.
                WalkThreads::Switched => return false,
                // The first walk since this engine started: what changed on
                // disk while it was down cannot be told apart from what did
                // not, threads least of all, and a tab may have refetched
                // the rows this walk has just replaced. One event for the
                // whole Reflection, which Fluid refetches.
                WalkThreads::FirstSinceStart => {
                    self.announce_reflection(
                        name,
                        "",
                        ReflectionChangeKind::Changed,
                        None,
                        actor.map(str::to_string),
                    );
                    return false;
                }
            },
            // A targeted pass: what it read is what the next walk compares.
            None => {
                for change in &found {
                    if change.kind == crystalline_index::ReflectionPathKind::Threads {
                        self.remember_threads(name, &change.path, change.checksum.as_deref());
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        let changes: Vec<&crystalline_index::ReflectionPathChange> = found
            .iter()
            .filter(|change| seen.insert((change.path.as_str(), change.kind)))
            .collect();
        if changes.is_empty() {
            return false;
        }
        let threads = changes
            .iter()
            .any(|change| change.kind == crystalline_index::ReflectionPathKind::Threads);
        if changes.len() > crate::changes::COLLAPSE_THRESHOLD {
            self.announce_reflection(
                name,
                "",
                ReflectionChangeKind::Changed,
                None,
                actor.map(str::to_string),
            );
            return threads;
        }
        let mut threads_heard = false;
        for change in changes {
            let threads_change = change.kind == crystalline_index::ReflectionPathKind::Threads;
            let heard = self.announce(Change::Reflection(crate::changes::ReflectionChanged {
                domain: name.to_string(),
                path: change.path.clone(),
                kind: change.kind.into(),
                from: None,
                actor: actor.map(str::to_string),
                checksum: change.checksum.clone(),
                audience: None,
            }));
            threads_heard |= threads_change && heard.is_some();
        }
        threads_heard
    }

    /// The threads changes a complete walk of `name` found against what the
    /// engine remembers: a threads file whose checksum differs or is new,
    /// and one that is gone while its page stays. A walk with the
    /// Reflection off, and the first walk in effect after one, are
    /// [`WalkThreads::Switched`]; the first walk since this engine started
    /// is [`WalkThreads::FirstSinceStart`]. Entries of domains no longer
    /// registered are dropped on the way, so a removed or renamed domain
    /// leaves nothing behind.
    fn walk_threads_changes(
        &self,
        name: &str,
        walk: &crystalline_index::ReflectionWalk,
    ) -> WalkThreads {
        use crystalline_index::{ReflectionPathChange, ReflectionPathKind};
        let registered = self.registered_domain_entries();
        let mut walks = self
            .reflection_walks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        walks.retain(|domain, _| registered.contains_key(domain));
        if !walk.effective {
            walks.insert(name.to_string(), None);
            return WalkThreads::Switched;
        }
        let before = match walks.insert(name.to_string(), Some(walk.threads.clone())) {
            None => return WalkThreads::FirstSinceStart,
            Some(None) => return WalkThreads::Switched,
            Some(Some(before)) => before,
        };
        let mut changes: Vec<ReflectionPathChange> = walk
            .threads
            .iter()
            .filter(|(page, sum)| before.get(*page) != Some(*sum))
            .map(|(page, sum)| ReflectionPathChange {
                path: page.clone(),
                kind: ReflectionPathKind::Threads,
                checksum: Some(sum.clone()),
            })
            .collect();
        changes.extend(
            before
                .keys()
                .filter(|page| !walk.threads.contains_key(*page) && walk.pages.contains(*page))
                .map(|page| ReflectionPathChange {
                    path: page.clone(),
                    kind: ReflectionPathKind::Threads,
                    checksum: None,
                }),
        );
        WalkThreads::Changed(changes)
    }

    /// Carry what the last walk saw of `old`'s Reflection over to `new`.
    pub(crate) fn rename_reflection_walk(&self, old: &str, new: &str) {
        let mut walks = self
            .reflection_walks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(seen) = walks.remove(old) {
            walks.insert(new.to_string(), seen);
        }
    }

    /// Note the checksum of the threads file of `page` as written or read
    /// now (`None`: it is gone), so the next complete walk compares with it.
    /// Nothing is noted for a domain no walk in effect has seen yet.
    pub(crate) fn remember_threads(&self, domain: &str, page: &str, checksum: Option<&str>) {
        let mut walks = self
            .reflection_walks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(Some(threads)) = walks.get_mut(domain) {
            match checksum {
                Some(sum) => {
                    threads.insert(page.to_string(), sum.to_string());
                }
                None => {
                    threads.remove(page);
                }
            }
        }
    }

    /// Announce a batch of changes one verb made in one domain, through the
    /// same listing filter and collapse rule a sync report goes through.
    pub(crate) fn announce_paths(&self, name: &str, changes: Vec<PathChange>, actor: Option<&str>) {
        let report = SyncReport {
            domain: name.to_string(),
            changes,
            ..SyncReport::default()
        };
        self.announce_report(name, &report, actor);
    }

    /// Announce the drafts one pass dropped in `domain`, collapsed the way a
    /// sync report is: each one at or below `COLLAPSE_THRESHOLD`, one
    /// `domain` event above it, so leaving review mode over a large overlay
    /// does not evict the ring and reset every other tab.
    pub(crate) fn announce_draft_drops(&self, domain: &str, batch: Vec<EngramChanged>) {
        if batch.len() > crate::changes::COLLAPSE_THRESHOLD {
            self.announce_domain(domain, None, None);
            return;
        }
        for change in batch {
            self.announce(Change::Engram(change));
        }
    }

    /// Announce that a whole domain moved, when nothing finer can be said.
    /// `audience` is `Some`, from [`Self::domain_audience`] read a moment
    /// earlier, only for the old name leaving a rename and for a removal
    /// (ruled 2026-09-27): that name's privacy record is about to disappear,
    /// so the frame must not be filtered against a session's own cache or a
    /// fresh `hidden_domains` call, either of which can answer from a
    /// registry the change itself is emptying (or, symmetrically, still
    /// answer "member" a moment after that stopped being true). Every other
    /// call passes `None`: a rename's new name is re-keyed, not destroyed,
    /// so it keeps the ordinary per-session lazy check.
    pub(crate) fn announce_domain(
        &self,
        name: &str,
        actor: Option<&str>,
        audience: Option<DomainAudience>,
    ) {
        self.announce(Change::Domain(DomainChanged {
            domain: name.to_string(),
            actor: actor.map(str::to_string),
            audience,
        }));
    }

    /// The identities that may read `name` right now, read from the privacy
    /// and membership records through [`crate::scope::DomainAccess::readers_of`].
    /// Used only to capture a rename's old name and a removal's audience in
    /// the instant before the change takes the name out of those records
    /// (ruled 2026-09-27).
    ///
    /// Fails closed and never fails the caller: with no resolver installed
    /// (a daemonless engine, or a daemon whose HTTP surface has not installed
    /// one yet when a startup rename runs) or a record read that errs, the
    /// answer is `Accounts` with nobody in it. The owner still hears the
    /// event and nobody else does, and a notification never vetoes the
    /// rename or the removal it describes.
    pub(crate) async fn domain_audience(&self, name: &str) -> DomainAudience {
        let nobody = || DomainAudience::Accounts(HashSet::new());
        let Some(access) = self.domain_access.get() else {
            return nobody();
        };
        match access.readers_of(name).await {
            Ok(None) => DomainAudience::Everyone,
            Ok(Some(accounts)) => DomainAudience::Accounts(accounts),
            Err(e) => {
                tracing::warn!(
                    domain = name,
                    "reading who may see '{name}' failed ({e}); its rename or removal is announced to the machine owner only"
                );
                nobody()
            }
        }
    }

    /// Capture `name`'s audience on the bus for as long as the returned hold
    /// lives: every event under that name, the domain event and the engram
    /// events a rename or removal emits under it alike, carries the snapshot,
    /// and so does every event the ring already holds for it, since a path
    /// under the old name leaks the name as surely as the domain event does.
    /// Taken before the change starts; dropped once its last event is out.
    pub(crate) fn capture_audience(
        &self,
        name: &str,
        audience: DomainAudience,
    ) -> AudienceHold<'_> {
        self.changes.capture(name, audience);
        AudienceHold {
            bus: &self.changes,
            name: name.to_string(),
        }
    }

    /// How the shipped agent skills are served over MCP: the value this engine
    /// was **built** with, not the live setting.
    ///
    /// Deliberately unlike [`Engine::github_enabled`] beside it. This one
    /// shapes three MCP list endpoints (the `skills` tool, the five
    /// `skill://` resources and the two prompts), and MCP 2026-07-28's
    /// SEP-2567 says a list "MUST NOT vary per-connection or as a side effect
    /// of other requests on the connection". Read live, a `configure set
    /// skills.serve` moved all three lists on the very connection that made
    /// the call. So the effective value is snapshotted while the engine is
    /// built and never re-read, which is the only layer where stdio, HTTP,
    /// embedded and the degraded stub all agree - over HTTP rmcp rebuilds the
    /// server per request from this same shared engine, so freezing anything
    /// higher up would have left that transport moving.
    ///
    /// `configure` still writes the setting; it applies at the next daemon
    /// start, which is what `startup_effective: true` (`settings.rs`) tells
    /// the user through `change_note`. That flag is the label on this
    /// behaviour, never the mechanism: its only consumer is that note.
    pub fn skills_serve(&self) -> crystalline_core::config::SkillsServe {
        self.skills_serve
    }

    /// How the MCP server encodes list-shaped tool results, from the
    /// effective `service.response_format`. Read per response, so a runtime
    /// configure switch applies from the next tool call on.
    pub fn response_format(&self) -> ResponseFormat {
        self.config.read().unwrap().response_format()
    }

    /// The OKF actor to record as `generated.by` for a write, resolved fresh
    /// per call so a runtime `configure` of `identity.actor` applies from the
    /// next write on.
    ///
    /// Resolution order: the `identity.actor` setting when set, then the
    /// caller-supplied identity (`clientname/version` for an MCP client,
    /// `process:crystalline-cli` for a CLI-driven write), then
    /// [`DEFAULT_ACTOR`].
    pub fn actor(&self, client: Option<&str>) -> String {
        if let Some(configured) = self.config.read().unwrap().identity_actor() {
            return configured.to_string();
        }
        client
            .map(sanitize_actor)
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| DEFAULT_ACTOR.to_string())
    }

    /// The active embedding model id.
    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    /// This instance's collaboration id, or empty when collaboration is off.
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// The host-lock heartbeat interval in seconds, for the daemon's timer.
    pub fn heartbeat_secs(&self) -> u64 {
        self.heartbeat_secs.max(1) as u64
    }

    // --- host locks ----------------------------------------------------------

    /// Claim the host lock for one file domain against a locked store. Records
    /// the domain in `hosted` on success and drops it on a loss, so the heartbeat
    /// timer and embed scoping stay in step with what this instance actually
    /// hosts. A domain it gains is handed to the daemon's watcher.
    async fn claim_file_host(
        &self,
        store: &dyn Store,
        name: &str,
        root: &Path,
        take_over: bool,
    ) -> Result<HostClaim> {
        self.claim_file_host_as(store, name, root, take_over, true)
            .await
    }

    /// [`Engine::claim_file_host`]; `to_watcher` false for the watcher's
    /// own claim, which arms the domain itself.
    async fn claim_file_host_as(
        &self,
        store: &dyn Store,
        name: &str,
        root: &Path,
        take_over: bool,
        to_watcher: bool,
    ) -> Result<HostClaim> {
        // The row is looked up, not written: on a shared database each
        // instance keeps the domain at its own path, and an instance that
        // does not get the lock must not write its path over the host's. A
        // domain with no row yet is registered here, as the claim needs its
        // id; the path is written only once the lock is this instance's.
        let root_text = root.to_string_lossy();
        let id = match store.domain_id(name).await? {
            Some(id) => id,
            None => {
                store
                    .upsert_domain(name, Some(&root_text), DomainKind::File)
                    .await?
            }
        };
        let now = now_offset().rfc3339();
        let stale_before = (time::now() - time::seconds(self.stale_secs)).rfc3339();
        // A long-running engine re-claims each domain it syncs, and a domain
        // it already holds under the lease it keeps, with a heartbeat the
        // timer keeps fresh, is answered from the lock row with nothing
        // written: an idle domain synced on every watcher flush must not
        // rewrite its lock each time. The window is at most half the stale
        // threshold, so a walk that follows still has the margin a fresh
        // claim gives it. A one-shot command always claims, so the token it
        // gives back is its own.
        let held = if self.is_one_shot() {
            None
        } else {
            self.leases.lock().unwrap().get(name).cloned()
        };
        let reclaimed = match &held {
            Some(lease) => {
                let fresh = (2 * self.heartbeat_secs).min(self.stale_secs / 2);
                let fresh_since = (time::now() - time::seconds(fresh)).rfc3339();
                crystalline_index::held_claim(
                    store,
                    id,
                    &self.instance_id,
                    &self.label,
                    lease,
                    &fresh_since,
                )
                .await?
            }
            None => None,
        };
        // On a shared database a claim that takes the domain from another
        // instance, or from no known one, also marks a host move: this disk
        // may lack files the previous host wrote, so the complete walks keep
        // the rows they do not see until that is resolved (Task 50).
        let claimed = match reclaimed {
            Some(claimed) => claimed,
            None => {
                crystalline_index::claim_host_marking_moves(
                    store,
                    id,
                    &self.instance_id,
                    &self.label,
                    &now,
                    &stale_before,
                    take_over,
                )
                .await?
            }
        };
        if claimed.claim.is_acquired() {
            store
                .upsert_domain(name, Some(&root_text), DomainKind::File)
                .await?;
        }
        // The claim's token is kept for the release, the newest one: every
        // claim writes a new token, a re-claim of a domain held here too
        // (unless it was answered from the row above, which keeps the token
        // and so the lease as it is). A re-claim of a lock this engine
        // already holds keeps the claim the first one replaced, so a one-shot
        // command gives the lock back to this machine's daemon, not to its
        // own earlier claim.
        {
            let mut leases = self.leases.lock().unwrap();
            match claimed.lease() {
                Some(mut lease) => {
                    if let Some(held) = leases.get(name)
                        && lease.over.as_deref() == Some(held.token.as_str())
                    {
                        lease.over = held.over.clone();
                    }
                    leases.insert(name.to_string(), lease);
                }
                None => {
                    leases.remove(name);
                }
            }
        }
        // A take-over is logged with both names: with --take-over, or on
        // its own once the holder sent no heartbeat for the stale threshold
        // (a sync, a Reflection request or a daemon start here).
        if let Some(old) = &claimed.took_from {
            if old.heartbeat_at.as_str() < stale_before.as_str() {
                tracing::warn!(
                    "{} took over the host lock of domain '{name}' from {}, which sent no heartbeat since {}",
                    claimed.label,
                    old.label,
                    old.heartbeat_at
                );
            } else {
                tracing::warn!(
                    "{} took over the host lock of domain '{name}' from {} with --take-over",
                    claimed.label,
                    old.label
                );
            }
        }
        if claimed.claim.is_acquired() {
            *self.resolved_label.lock().unwrap() = Some(claimed.label.clone());
        }
        let claim = claimed.claim;
        if self.is_one_shot() && claim.is_acquired() {
            self.taken.lock().unwrap().insert(name.to_string());
            // Also kept for the end of the process, whatever path it leaves
            // by ([`release_command_locks_everywhere`]).
            if let Some(lease) = self.leases.lock().unwrap().get(name).cloned() {
                COMMAND_LEASES.lock().unwrap().push(CommandLease {
                    store: self.store.clone(),
                    domain: id,
                    instance_id: self.instance_id.clone(),
                    lease,
                });
            }
        }
        let moved = match &claim {
            HostClaim::Acquired { .. } => self
                .hosted
                .write()
                .unwrap()
                .insert(name.to_string(), id)
                .is_none(),
            HostClaim::HeldByOther(_) => self.hosted.write().unwrap().remove(name).is_some(),
        };
        if moved {
            self.announce_host_moved(name);
            // A daemon that gains a domain watches it from now on, whatever
            // claimed it (a sync, a Reflection write), and walks it once:
            // the watcher arms a new domain and runs a catch-up sync for one
            // it already watches.
            if to_watcher
                && claim.is_acquired()
                && !self.is_one_shot()
                && let Some(tx) = &self.watch_tx
            {
                let _ = tx.send(WatchEvent::Add(name.to_string(), root.to_path_buf()));
            }
        }
        Ok(claim)
    }

    /// Tell the domain's listeners that the instance serving its Reflection
    /// changed (R92): on a shared database the host lock decides which
    /// instance serves it, so gaining or losing the lock moves the Reflection
    /// to or from here as a switch does. Announced as `switched`, the event
    /// a Reflection reader already re-reads the status on, and only when the
    /// switch is on, since an off Reflection is served nowhere.
    fn announce_host_moved(&self, name: &str) {
        if self.reflection_switch(name) != crystalline_core::ReflectionSwitch::Off {
            self.announce_reflection(
                name,
                "",
                crate::changes::ReflectionChangeKind::Switched,
                None,
                None,
            );
        }
    }

    /// Whether another instance holds this domain's host lock and is still
    /// heartbeating on it, as of `now`.
    ///
    /// The liveness rule is [`Engine::claim_file_host`]'s, not a second one:
    /// a heartbeat older than `stale_secs` is stale, and a takeover is exactly
    /// what a claim would be allowed to do at that point. Read through the
    /// threshold rather than through a lexical `stale_before` string because
    /// this compares one instant rather than filtering a query, and a parse
    /// that fails is read as live - the direction that keeps rows.
    ///
    /// Only [`Engine::collect_orphaned_domains`] asks. On a shared database
    /// several instances register different domains against one index, so a
    /// domain this instance has no registration for may be another's current
    /// work, and another instance's live registration is a registration.
    fn hosted_elsewhere(&self, row: &DomainStats, now: Stamp) -> bool {
        self.held_elsewhere(
            row.host_instance_id.as_deref(),
            row.host_heartbeat_at.as_deref(),
            now,
        )
    }

    /// [`Engine::hosted_elsewhere`] over a holder and its heartbeat as read,
    /// for a caller that has a [`crystalline_index::DomainHost`] rather than
    /// a stats row.
    pub(super) fn held_elsewhere(
        &self,
        holder: Option<&str>,
        beat: Option<&str>,
        now: Stamp,
    ) -> bool {
        let Some(holder) = holder.filter(|h| !h.is_empty()) else {
            return false;
        };
        if holder == self.instance_id {
            return false;
        }
        let Some(beat) = beat else {
            return false;
        };
        match time::parse_rfc3339(beat) {
            Some(beat) => now.since(beat.stamp()) <= time::seconds(self.stale_secs),
            None => true,
        }
    }

    /// Claim the host lock for a file domain by name (resolving its root and
    /// locking the store), for the daemon's watch-arming path. A no-op that
    /// reports `Acquired` when collaboration is off or the domain is virtual, so
    /// the caller arms the watch uniformly.
    pub async fn claim_host(&self, name: &str, take_over: bool) -> Result<HostClaim> {
        // A domain a rename has paused is claimed by the sync that ends the
        // rename, under the name it ends with.
        if self.instance_id.is_empty() || self.is_renaming(name) {
            return Ok(HostClaim::Acquired {
                token: String::new(),
            });
        }
        let ContentSource::File { root } = self.content_source(name)? else {
            return Ok(HostClaim::Acquired {
                token: String::new(),
            });
        };
        let store = self.store.lock().await;
        self.claim_file_host_as(&*store, name, &root, take_over, false)
            .await
    }

    /// Renew this instance's heartbeat on every host lock it holds. A lock that
    /// no longer belongs to this instance (another took it over) is dropped from
    /// `hosted` so this instance stops renewing and hosting it. Called on the
    /// daemon's periodic timer and a no-op when collaboration is off.
    pub async fn renew_hosts(&self) {
        if self.instance_id.is_empty() {
            return;
        }
        let hosted: Vec<(String, DomainId)> = self
            .hosted
            .read()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        if hosted.is_empty() {
            return;
        }
        let now = now_offset().rfc3339();
        let store = self.store.lock().await;
        // The label is resolved again on each beat, so an instance that
        // raced a twin to the same bare name takes its short id here
        // ([`crystalline_index::instance_label`]).
        let label = match crystalline_index::instance_label(&*store, &self.label, &self.instance_id)
            .await
        {
            Ok(label) => {
                self.host_renew_failures.succeeded(LABEL_KEY);
                *self.resolved_label.lock().unwrap() = Some(label.clone());
                label
            }
            Err(e) => {
                self.host_renew_failures.failed(
                    LABEL_KEY,
                    &format!(
                        "could not resolve this instance's label: {}",
                        crate::request_id::error_chain(&e)
                    ),
                    Instant::now(),
                );
                self.resolved_label
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_default()
            }
        };
        let beat = Instant::now();
        for (name, id) in hosted {
            match store
                .renew_domain_host(id, &self.instance_id, &label, &now)
                .await
            {
                Ok(true) => self.host_renew_failures.succeeded(&name),
                Ok(false) => {
                    let holder = match store.domain_host(id).await {
                        Ok(Some(host)) => host.label,
                        Ok(None) => "nobody".to_string(),
                        Err(_) => "unknown".to_string(),
                    };
                    log_lost_host_lock(&name, &holder, &self.own_label());
                    self.host_renew_failures.forget(&name);
                    self.hosted.write().unwrap().remove(&name);
                    self.announce_host_moved(&name);
                }
                Err(e) => self.host_renew_failures.failed(
                    &name,
                    &crate::request_id::error_chain(&e),
                    beat,
                ),
            }
        }
        // A domain this instance stopped hosting leaves no failure behind.
        let hosted = self.hosted.read().unwrap();
        self.host_renew_failures
            .retain(|name| name == LABEL_KEY || hosted.contains_key(name));
    }

    /// The label this instance records with its host locks: the one its
    /// latest claim or heartbeat resolved, else the name it was given.
    pub(crate) fn own_label(&self) -> String {
        self.resolved_label
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| self.label.clone())
    }

    /// Release every host lock this instance holds, for a graceful shutdown, so a
    /// successor acquires immediately instead of waiting out the stale threshold.
    /// A no-op when collaboration is off.
    pub async fn release_hosts(&self) {
        if self.instance_id.is_empty() {
            return;
        }
        let hosted: Vec<(String, DomainId)> = self
            .hosted
            .read()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        if hosted.is_empty() {
            return;
        }
        {
            let store = self.store.lock().await;
            for (name, id) in &hosted {
                // Released under the token of this instance's newest claim,
                // so a row another claim wrote since stays.
                let lease = self.leases.lock().unwrap().remove(name);
                if let Some(lease) = lease {
                    let _ = store
                        .release_domain_host(*id, &self.instance_id, &lease.token)
                        .await;
                }
            }
        }
        self.hosted.write().unwrap().clear();
    }

    // --- domain helpers ------------------------------------------------------

    /// Fail unless `name` is a registered domain, with the same
    /// [`EngineError::UnknownDomain`] naming the domains that do exist that
    /// every other verb produces.
    ///
    /// This is the check [`Engine::browse_domain`] opens with, exposed for a
    /// caller whose own verb does not resolve a domain but whose surface still
    /// has to: the REST engram listing addresses a domain in the path, where a
    /// name nobody registered is a missing resource rather than a filter that
    /// selected nothing. Search itself deliberately does not resolve its
    /// `domains` filter - an unmatched name there is simply a narrower filter -
    /// and that stays as it is.
    ///
    /// Scoped, and async for it: this raises the one error that names every
    /// other domain, so an unfiltered answer here would tell a caller asking
    /// for a domain that does not exist the name of every private domain on the
    /// instance. A domain the caller may not see is refused as an unregistered
    /// one, and the set the refusal lists is the visible set.
    ///
    /// The one gate every surface puts in front of a verb that takes a domain
    /// by name. A hidden name and a name nobody registered get the same bytes,
    /// and both are refused here rather than further in, where an unscoped
    /// lookup would list every registered domain, private ones included.
    pub async fn require_domain(&self, name: &str, scope: &crate::scope::Scope) -> Result<()> {
        let hidden = self.hidden_for(scope).await?;
        self.domain_entry_scoped(name, &hidden)?;
        Ok(())
    }

    /// Whether `name` is a team domain: a registered domain that carries a
    /// GitHub origin. [`EngineError::UnknownDomain`] when nobody registered
    /// it, which is a caller's missing resource rather than a false answer.
    ///
    /// The distinction a surface needs before offering anything origin-shaped:
    /// [`Engine::origin_status`] and [`Engine::origin_update`] both refuse a
    /// domain with no origin, and their refusal is one message for a request
    /// that could never have worked. Asking first lets a caller answer in its
    /// own terms - there is no sync status here, or there is nothing to sync -
    /// without parsing an error string.
    pub fn domain_has_origin(&self, name: &str) -> Result<bool> {
        Ok(self.domain_entry(name)?.origin.is_some())
    }

    /// What makes this domain the same domain as a copy elsewhere: the
    /// repository, folder and branch its origin tracks, on the forge
    /// `github.api_url` names. `None` for a domain with no origin, or one
    /// nobody registered. A connected machine compares it with its own
    /// domains' (spec A2, A3).
    pub fn origin_identity_of(&self, name: &str) -> Option<crystalline_remote::OriginIdentity> {
        let origin = self.domain_entry(name).ok()?.origin?;
        let api_url = self.config().github.and_then(|g| g.api_url);
        Some(crystalline_remote::OriginIdentity::of(
            &origin,
            api_url.as_deref(),
        ))
    }

    /// Resolve a registered domain to its content source: a filesystem root for
    /// a file domain, or the database for a virtual domain. Errors when the
    /// domain is not registered (the write path wants that), the layered lookup
    /// mirroring [`Engine::domain_entry`].
    pub(crate) fn content_source(&self, name: &str) -> Result<ContentSource> {
        let entry = self.domain_entry(name)?;
        Ok(self.source_of(&entry))
    }

    /// [`Engine::content_source`] for a scoped read: a domain the caller may
    /// not see resolves to no source at all, with the same
    /// [`EngineError::UnknownDomain`] a name nobody registered gets, its
    /// `registered` list filtered to the visible set.
    pub(crate) fn content_source_scoped(
        &self,
        name: &str,
        hidden: &HashSet<String>,
    ) -> Result<ContentSource> {
        let entry = self.domain_entry_scoped(name, hidden)?;
        Ok(self.source_of(&entry))
    }

    /// The content source implied by a domain entry: its filesystem root when it
    /// is a file domain with a path, else the database. A file domain with no
    /// path (an impossible config, but defended) falls back to the database.
    fn source_of(&self, entry: &DomainEntry) -> ContentSource {
        match entry.file_path() {
            Some(root) if !entry.is_virtual() => ContentSource::File { root },
            _ => ContentSource::Virtual,
        }
    }

    /// Whether `name` is a registered domain kept as files (a folder on
    /// disk), as opposed to a virtual domain kept in the database. A name
    /// this engine does not register is not. Per-domain Reflection
    /// collaborators are given only on a domain kept as files.
    pub fn kept_as_files(&self, name: &str) -> bool {
        self.domain_entry(name)
            .is_ok_and(|entry| matches!(self.source_of(&entry), ContentSource::File { .. }))
    }

    /// Whether this domain reviews changes before they land. A name nobody
    /// registers reviews nothing: the verb that asked is about to refuse it as
    /// unregistered anyway, and answering "yes" here would route a write into a
    /// draft of a domain that does not exist.
    #[doc(hidden)]
    pub fn reviews_changes(&self, name: &str) -> bool {
        self.domain_entry(name)
            .map(|entry| entry.is_overlay())
            .unwrap_or(false)
    }

    /// Whether `name`'s drafts still merge and settle: it reviews changes, or
    /// a fold of it began and did not finish
    /// ([`crate::overlay_journal::fold_unfinished`]). The pass and resolve ask
    /// this, so a fold that stopped part way still has a way to settle each
    /// draft before it is repeated. The draft conflict routes ask it too, and
    /// list nothing where it is false.
    #[doc(hidden)]
    pub fn drafts_stay_open(&self, name: &str) -> bool {
        self.reviews_changes(name)
            || self
                .journal_state_dir()
                .is_ok_and(|dir| crate::overlay_journal::fold_unfinished(&dir, name))
    }

    /// Whether `name` is a read-only domain: its MANIFEST as the team has it
    /// (the folder for a file domain, the base row for a virtual one, never a
    /// draft) says `read_only: on`. A name nobody registers is not read-only;
    /// the verb that asked refuses it as unregistered anyway.
    ///
    /// Takes the store lock for a virtual domain whose cache was never filled,
    /// so a caller must not hold the store guard across this call.
    pub async fn domain_is_read_only(&self, name: &str) -> bool {
        match self.content_source(name) {
            Ok(ContentSource::File { root }) => crystalline_core::read_only_at(&root).is_on(),
            Ok(ContentSource::Virtual) => {
                if !self
                    .virtual_names_loaded
                    .load(std::sync::atomic::Ordering::SeqCst)
                {
                    self.reload_virtual_manifests().await;
                }
                self.virtual_read_only.read().unwrap().contains(name)
            }
            Err(_) => false,
        }
    }

    /// Refuse a write into `name` while its MANIFEST says `read_only: on`.
    ///
    /// The one check every write path meets: the two write-view constructors
    /// call it, the destination of a cross-domain move calls it, and the few
    /// paths that write without a view call it by hand (the guard
    /// `every_instance_write_guard_meets_the_domain_flag` pins that list).
    ///
    /// **Screened first.** A domain `scope` may not see is answered exactly as
    /// an unregistered one, before the sentence can be reached: the refusal
    /// names the domain, and naming a private domain to a stranger is the leak
    /// the screen exists to close. The screen costs a visibility read only on
    /// a domain that is read-only, so a writable domain pays one MANIFEST read.
    pub async fn refuse_read_only_domain(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        // An unattended request writes only into the domains its run works
        // on (`crate::read_limit`). Asked here because every write path
        // meets this check.
        if let Some(limit) = crate::read_limit::current()
            && let Some(writes) = &limit.writes
            && !writes.iter().any(|d| d == name)
        {
            return Err(EngineError::Refused(format!(
                "this run works on {} and cannot write to {name}",
                writes.join(", ")
            )));
        }
        self.refuse_read_only_flag(name, scope).await?;
        self.require_file_host(name, scope).await
    }

    /// The read-only half of [`Engine::refuse_read_only_domain`] alone, for
    /// a preview (a dry run) that must say what a write would meet without
    /// claiming a host lock.
    pub(crate) async fn refuse_read_only_flag(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        if self.domain_is_read_only(name).await {
            self.require_domain(name, scope).await?;
            return Err(EngineError::DomainReadOnly(read_only_sentence(name)));
        }
        // An archived GitHub repository takes no push, so its domain takes
        // no write either, from anybody: read-only for everyone, instance
        // admins and the machine owner included, on a domain GitHub governs.
        // A daemon with no resolver installed governs nothing and skips
        // this; GitHub refuses the push to an archived repository anyway.
        // Read from what the governor last learned; this never asks GitHub.
        if let Some(repo) = self.github_archived_repo(name) {
            self.require_domain(name, scope).await?;
            return Err(EngineError::DomainReadOnly(archived_sentence(name, &repo)));
        }
        Ok(())
    }

    /// Whether this instance may write `name` in a sweep over several
    /// domains: a virtual domain always, a file domain unless another live
    /// instance holds its lock. With `claim`, a lock nobody holds or whose
    /// holder went silent is claimed through the host gate, as a write
    /// claims it; without (a dry run), nothing is claimed. A sweep leaves
    /// the others out and names them.
    pub(crate) async fn writes_domain_here(&self, name: &str, claim: bool) -> bool {
        if matches!(self.content_source(name), Ok(ContentSource::Virtual))
            || self.writes_here(name).await
        {
            return true;
        }
        if claim {
            return self
                .require_file_host(name, &crate::scope::Scope::Unrestricted)
                .await
                .is_ok();
        }
        let store = self.store.lock().await;
        let holder = match store.domain_id(name).await {
            Ok(Some(id)) => store.domain_host(id).await.ok().flatten(),
            _ => None,
        };
        drop(store);
        holder.is_none_or(|host| {
            host.instance_id == self.instance_id || self.lock_is_stale(&host.heartbeat_at)
        })
    }

    /// The host gate of a write into a file domain on a shared database:
    /// only the instance that holds the domain's host lock writes it (its
    /// files are its disk's, and its rows follow them). Part of
    /// [`Engine::refuse_read_only_domain`], the one check every write meets,
    /// so every write path meets this too.
    ///
    /// The lock row is read on every write (one query), so a host that lost
    /// the lock while it slept refuses at once. A lock another live instance holds
    /// refuses, naming that instance (to a caller who is not signed in, as
    /// "another instance"). A lock nobody holds, or whose holder sent no
    /// heartbeat for the stale threshold, is claimed here, as a sync claims
    /// it: every caller of this gate is a write its surface already allowed.
    /// A command without a daemon claims it too and gives it back when the
    /// command ends ([`Engine::release_command_locks`]). Off a shared
    /// database, without an instance id, for a virtual domain and while a
    /// rename has the domain paused, nothing is checked.
    pub(crate) async fn require_file_host(
        &self,
        name: &str,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        if self.instance_id.is_empty() || self.is_renaming(name) || !self.store_is_shared().await {
            return Ok(());
        }
        let Ok(ContentSource::File { root }) = self.content_source(name) else {
            return Ok(());
        };
        let store = self.store.lock().await;
        let holder = match store.domain_id(name).await? {
            Some(id) => store.domain_host(id).await?,
            None => None,
        };
        // Read again even when this instance remembers hosting the domain,
        // so a host that slept and lost the lock refuses at once rather than
        // at its next heartbeat.
        if let Some(host) = holder.as_ref()
            && host.instance_id == self.instance_id
            && (self.hosted.read().unwrap().contains_key(name)
                || !self.lock_is_stale(&host.heartbeat_at))
        {
            // This machine holds it (its daemon, an embedded session or
            // another command), the same disk under the same id.
            return Ok(());
        }
        if let Some(host) = holder.as_ref()
            && host.instance_id != self.instance_id
            && !self.lock_is_stale(&host.heartbeat_at)
        {
            drop(store);
            if self.hosted.write().unwrap().remove(name).is_some() {
                log_lost_host_lock(name, &host.label, &self.own_label());
                self.announce_host_moved(name);
            }
            return Err(file_host_refusal(
                name,
                &self.host_label_for(&host.label, scope),
            ));
        }
        match self.claim_file_host(&*store, name, &root, false).await? {
            HostClaim::Acquired { .. } => Ok(()),
            HostClaim::HeldByOther(host) => Err(file_host_refusal(
                name,
                &self.host_label_for(&host.label, scope),
            )),
        }
    }

    /// Whether a write into `name` would pass the host gate without
    /// claiming anything: off a shared database, without an instance id, or
    /// while this instance hosts the domain.
    pub(crate) async fn writes_here(&self, name: &str) -> bool {
        self.instance_id.is_empty()
            || self.hosted.read().unwrap().contains_key(name)
            || !self.store_is_shared().await
    }

    /// Whether a heartbeat is older than the stale threshold; one that does
    /// not parse counts as live, the direction that refuses.
    fn lock_is_stale(&self, beat: &str) -> bool {
        time::parse_rfc3339(beat)
            .is_some_and(|beat| time::now().since(beat.stamp()) > time::seconds(self.stale_secs))
    }

    /// The host's label as `scope` may read it: a caller who is not signed
    /// in (and not the open tier) reads "another instance", since the label
    /// is a machine's hostname or address.
    pub(crate) fn host_label_for(&self, label: &str, scope: &crate::scope::Scope) -> String {
        if matches!(scope, crate::scope::Scope::Anonymous) && self.auth_mcp() {
            reflection::ANOTHER_INSTANCE.to_string()
        } else {
            label.to_string()
        }
    }

    /// Give back the host locks a command without a daemon claimed for its
    /// writes, when it is done. A no-op for a daemon and an embedded
    /// session, which keep theirs.
    pub async fn release_command_locks(&self) {
        self.release_taken_hosts().await;
    }

    /// Whether nothing may be written into `name` by anybody right now: its
    /// MANIFEST says `read_only: on`, or GitHub governs it and its
    /// repository is archived ([`Engine::github_archived_repo`]). The filter
    /// every sweep and loop that writes into other domains on its own (link
    /// rewrites, retags, listings after a pull, the automation loops) leaves
    /// a domain out by.
    pub(crate) async fn writes_refused(&self, name: &str) -> bool {
        self.domain_is_read_only(name).await || self.github_archived_repo(name).is_some()
    }

    /// Every registered domain that is read-only right now.
    pub async fn read_only_domain_names(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        for name in self.registered_domain_entries().keys() {
            if self.domain_is_read_only(name).await {
                out.insert(name.clone());
            }
        }
        out
    }

    /// The refusal a policy key earns from a caller who may not change it:
    /// the manager rule, or for a key only an instance admin changes
    /// ([`crystalline_core::PolicyRole::Admin`]) the admin rule. One spelling
    /// for the policies path and the MANIFEST text paths, so a person reads
    /// the same rule whichever way they tried.
    pub(crate) fn policy_key_refusal(domain: &str, key: &str) -> EngineError {
        policy_key_refusal_in(crystalline_core::policy_registry(), domain, key)
    }

    /// The refusal a save of the whole MANIFEST earns from a caller who does
    /// not manage the domain. It names the whole save, since an editor
    /// still edits the routing and the sections through the other paths.
    pub(crate) fn manifest_refusal(domain: &str) -> EngineError {
        EngineError::Forbidden(format!(
            "only a manager of '{domain}', its owner or an instance admin may save its whole \
             MANIFEST"
        ))
    }

    /// Whether writing `after` as `domain`'s MANIFEST switches `read_only`
    /// on: the base MANIFEST says off and `after` says on. Read against the
    /// base and never a draft, so a draft that already says `on` is still a
    /// switch-on at its next edit. The cheap text read goes first, so a
    /// MANIFEST write that leaves the flag alone never reads the base.
    pub(crate) async fn switches_read_only_on(&self, domain: &str, after: &str) -> bool {
        crystalline_core::read_only_of_source(after).is_on()
            && !self.domain_is_read_only(domain).await
    }

    /// The policy keys writing `after` as `domain`'s MANIFEST would change,
    /// among those a text write is gated on (see [`text_gated_policy`]).
    /// Compared with the base MANIFEST and never a draft, as the `read_only`
    /// check always was: a draft that already holds a change still holds it
    /// at its next edit. A MANIFEST that is not there yet reads as the empty
    /// text, every key at its default.
    pub(crate) async fn manifest_policy_changes(
        &self,
        domain: &str,
        after: &str,
    ) -> Result<Vec<&'static str>> {
        let before = self.manifest_source(domain).await?.markdown;
        Ok(
            crystalline_core::changed_policy_keys(domain, &before, after)
                .into_iter()
                .filter(|key| text_gated_policy(key))
                .collect(),
        )
    }

    /// Refuse a MANIFEST write that changes a policy key, unless `scope` may
    /// change that key through the policies: a manager of the domain, its
    /// owner or an instance admin, and the open tier for every key but
    /// `read_only` (`Engine::require_policy_writer`, decision D10 and spec
    /// A-1). Every MANIFEST text writer calls it with the text it is about
    /// to write, so a policy reads the same rule whichever way it is
    /// changed. Everything else in the MANIFEST (routing, description,
    /// sections) stays open to whoever may write the domain.
    pub async fn refuse_policy_changes(
        &self,
        domain: &str,
        after: &str,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        for key in self.manifest_policy_changes(domain, after).await? {
            self.require_policy_writer(domain, key, scope).await?;
        }
        Ok(())
    }

    /// Refuse a delete of `domain`'s MANIFEST, or a move that takes it away,
    /// when that would set a policy key back to its default, unless `scope`
    /// may change that key: the check [`Engine::refuse_policy_changes`]
    /// makes against the empty text, which reads as every key at its
    /// default. The refusal says the removal is why.
    pub(crate) async fn refuse_manifest_reset(
        &self,
        domain: &str,
        scope: &crate::scope::Scope,
    ) -> Result<()> {
        for key in self.manifest_policy_changes(domain, "").await? {
            if let Err(err) = self.require_policy_writer(domain, key, scope).await {
                return Err(match err {
                    EngineError::Forbidden(sentence) => EngineError::Forbidden(format!(
                        "{sentence}; removing the MANIFEST would set it back to its default"
                    )),
                    other => other,
                });
            }
        }
        Ok(())
    }

    /// Whether `identifier` names `domain`'s MANIFEST, resolved the way a
    /// write resolves it. For the MCP handlers, which refuse every edit of a
    /// read-only domain's MANIFEST in their own words (spec A-1).
    pub async fn names_manifest(&self, domain: &str, identifier: &str) -> bool {
        matches!(
            self.resolve_in(identifier, domain).await,
            Ok((desc, _)) if is_manifest_path(&desc.path)
        )
    }

    /// Whether `scope` writes `target` in `domain` as the domain's manager
    /// although the capped write right refuses them: `target` is the
    /// domain's own MANIFEST, written in place or deleted, and `scope` may
    /// save it whole ([`Engine::require_manifest_saver`]: a manager of the
    /// domain, its owner or an instance admin, read uncapped by the instance
    /// role, with the write list). The one rule the write gates of MCP and
    /// REST ask after their capped gate refused for the instance role or the
    /// membership, so an instance viewer who manages a domain edits, saves,
    /// captures over and deletes its MANIFEST. A move is never this rule's,
    /// at either end: it takes the text out of the MANIFEST or puts an
    /// ordinary engram's text in, so it keeps the plain gate. Every other
    /// gate the write meets stays: the policy and admin key checks, the reset
    /// rule of a delete, the lock.
    ///
    /// The identifier is resolved through `DomainView::for_write` (a
    /// reviewing domain answers with this caller's own draft), and only the
    /// exact path `MANIFEST.md` counts: no other spelling of the file, no
    /// `MANIFEST.md` in a folder. That is the gate's answer only: the
    /// surface then runs the verb inside [`crate::manager_write::admitted`],
    /// and the verb refuses unless what it resolves through its own view (a
    /// joined draft included) is that `MANIFEST.md`, so a title or permalink
    /// changed in between, or a draft that answers the name otherwise, never
    /// writes another engram.
    pub async fn writes_manifest_as_manager(
        &self,
        domain: &str,
        target: ManifestTarget<'_>,
        scope: &crate::scope::Scope,
    ) -> bool {
        let Ok(view) = DomainView::for_write(self, domain, scope).await else {
            return false;
        };
        let own = match target {
            ManifestTarget::Engram(identifier) => matches!(
                view.resolve(identifier).await,
                Ok((desc, _)) if is_manifest_path(&desc.path)
            ),
            // A capture over the MANIFEST: at the root, titled after it, and
            // an overwrite. An overwrite lands on what holds its permalink
            // (`permalink_holder`, the landing's own question), so that must
            // be the MANIFEST itself.
            ManifestTarget::Capture {
                folder,
                title,
                overwrite,
            } => {
                let at_root = folder.is_none_or(str::is_empty);
                let named = Self::engram_destination(folder, title)
                    .is_ok_and(|(_, permalink)| permalink == MANIFEST_PERMALINK);
                let holder = match (
                    at_root && named && overwrite,
                    self.domain_source(domain).await,
                ) {
                    (true, Ok((domain_id, _))) => view
                        .permalink_holder(domain_id, MANIFEST_PERMALINK)
                        .await
                        .ok()
                        .flatten(),
                    _ => None,
                };
                holder.is_some_and(|path| is_manifest_path(&path))
            }
        };
        drop(view);
        let admitted = own && self.require_manifest_saver(domain, scope).await.is_ok();
        if admitted {
            self.take_manager_admission_hold().await;
        }
        admitted
    }

    /// Whose drafts a READ may lay over the base, for the verbs that answer
    /// across domains: search, the similar advisory and the graph.
    ///
    /// [`DomainView::for_read`] asks this question of one domain and answers
    /// `None` where that domain takes changes directly, so a read of an engram
    /// in such a domain sees the folder whatever rows are left in the index.
    /// These three verbs have no single domain to ask - one query spans them -
    /// so they ask whether ANY domain they can touch reviews changes, and name
    /// no actor at all when none does. An instance with no reviewing domain
    /// anywhere therefore asks exactly the question it asked before the actor
    /// dimension existed, and a domain that stopped reviewing with rows still
    /// in the index (a fold that failed halfway, an edited config, an
    /// environment variable unset) stops shadowing its own folder.
    ///
    /// **The residue, because it is real.** A query that spans a reviewing
    /// domain AND one that has stopped reviewing still carries the actor, so
    /// the stale rows of the second are still shadowing there. Screening it per
    /// domain means the index deciding row by row, which is a `SearchQuery`
    /// carrying a set of reviewing domain ids into both backends' statements -
    /// a schema-shaped change this wave's migrations are pinned against. What
    /// closes it instead is the recovery being reachable: the rows are folded
    /// or discarded (`crystalline domain review <name> direct`), and
    /// `restore_overlays` no longer mirrors them back on the next sync.
    fn reading_actor(&self, scope: &crate::scope::Scope, requested: &[String]) -> Option<String> {
        let actor = crate::scope::overlay_actor(scope)?;
        let reviewing = if requested.is_empty() {
            // Every domain in range is every domain this process knows, and the
            // question is asked of what is already in memory: the effective
            // config plus the domains discovered since startup. NOT through
            // `registered_domain_names`, which re-reads and re-parses the
            // config file - this runs on every search, every write receipt's
            // advisory and every graph slice, and a file read on that path is
            // the shape of regression this wave has already paid for once. The
            // cost of the narrower answer is one sync pass: a domain another
            // process put into review mode a moment ago names no actor until
            // this process notices it, which costs its own drafts a place in
            // this reader's search until then and nothing else.
            let config = self.config.read().unwrap();
            let discovered = self.discovered_domains.read().unwrap();
            config.domains.values().any(DomainEntry::is_overlay)
                || discovered.values().any(DomainEntry::is_overlay)
        } else {
            requested.iter().any(|name| self.reviews_changes(name))
        };
        reviewing.then_some(actor)
    }

    /// The open document's text for this engram, when a room is open over it in
    /// this view: the one probe the verbs that guard on a checksum share.
    ///
    /// **Why it is shared.** `read_engram` answers from the room while one is
    /// open, and the checksum it hands back is the LIVE text's - that is what
    /// makes read-then-edit work while somebody is typing. A verb that then
    /// compared the caller's checksum against the stored text would refuse
    /// exactly the caller who did what the receipt told them to do, and send
    /// them back to a read that answers the same value again. So the read, the
    /// split and the delete ask this one question and compare against one
    /// answer.
    ///
    /// **It must be called above every file lock.** The room's saver holds the
    /// session state lock across `Engine::save_engram`, which takes the file
    /// lock, so a probe under that lock closes a cycle nothing times out of.
    /// `no_engine_function_composes_into_a_room_under_a_file_write_lock` scans
    /// for exactly that and names `.live_text(` among its needles, so a caller
    /// that gets this wrong fails the suite rather than the field.
    ///
    /// **Only a room that saves answers.** A read shows what an edit would
    /// write to, and an edit composes only into a room that will save it
    /// (`Engine::apply_source_edit_staged`); one in conflict, with a failed
    /// save, or past its final save sends the edit to the file or the row
    /// behind it. So this probe answers `None` for such a room, and every
    /// verb that guards on a checksum reads and compares the stored text it
    /// will write. [`Engine::room_at`] is the look that sees it anyway.
    async fn live_text_at(
        &self,
        desc: &EngramDescriptor,
        view: &DomainView<'_>,
    ) -> Option<crate::collab::session::LiveText> {
        self.room_at(desc, view).await.filter(|live| live.saving)
    }

    /// The room open over this engram in this view, whether or not it will
    /// save: for a caller that tells somebody about a room that cannot save.
    /// Called above every file lock, as [`Engine::live_text_at`] is.
    async fn room_at(
        &self,
        desc: &EngramDescriptor,
        view: &DomainView<'_>,
    ) -> Option<crate::collab::session::LiveText> {
        let rooms = self.collab_rooms()?;
        rooms
            .live_text(&desc.domain, &desc.permalink, view.actor())
            .await
    }

    /// [`Engine::actor`] for a write that joins a draft overlay: the identity
    /// the calling surface composed, and never the configured
    /// `identity.actor`.
    ///
    /// The setting is an operator's answer to "what should this machine's
    /// writes be signed as", which is the right answer for work that lands in
    /// the shared folder. A draft is one account's own, so the account is what
    /// its provenance has to say - otherwise every actor's drafts in a reviewed
    /// domain are signed with the same house name and the review cannot tell
    /// them apart.
    fn draft_actor(&self, client: Option<&str>) -> String {
        client
            .map(sanitize_actor)
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| DEFAULT_ACTOR.to_string())
    }

    /// The actor a write records, given where it is landing: the composed
    /// identity for a draft, the configured one for a direct write.
    fn actor_for(&self, client: Option<&str>, overlay: Option<&str>) -> String {
        match overlay {
            Some(_) => self.draft_actor(client),
            None => self.actor(client),
        }
    }

    /// A draft's record: the parsed document with the WHOLE of it kept in the
    /// `content` column, and the permalink the row will answer to - the
    /// frontmatter's when it carries one, the path's slug when it does not.
    pub(crate) fn overlay_record(path: &str, text: &str) -> Result<EngramRecord> {
        // A draft row holds LF only, and its stamp describes what it holds.
        let text = crystalline_core::to_lf(text);
        let text = text.as_ref();
        let engram = parse_engram(text).map_err(|e| EngineError::Invalid(e.to_string()))?;
        let mut record = EngramRecord::from_engram(&engram, path, virtual_stamp(text));
        record.content = text.to_string();
        Ok(record)
    }

    /// Write one actor's deletion of a base row: a tombstone row standing at
    /// that path under the base row's own identity, and its mirror.
    ///
    /// The row is chunkless, which is the same shape the journal restore
    /// writes, so the two paths produce one thing rather than two: a deletion's
    /// text does not belong in the embedding backlog, and an actor who deletes
    /// a draft they had been writing must not leave that draft's chunks behind.
    /// [`Store::upsert_overlay`] keeps the row id stable across rewrites, so
    /// the chunks are cleared explicitly rather than left keyed to it.
    ///
    /// Answers `Some(warning)` for a mirror that failed after the row landed,
    /// for the reason [`Engine::write_overlay_entry`] gives at length.
    ///
    /// **A held row keeps its record, or keeps having none.** The deletion stands
    /// on what the draft it replaces started from, and an old draft's deletion
    /// stays unknown: today's team text would make a stale delete read as in step.
    /// With no row held the record is new, with `read` as its start, and it goes
    /// down before the row, as in [`DomainView::put`].
    ///
    /// **Except a held record of another path.** The draft came from elsewhere or
    /// was new, and the team has since added a file here. She never saw that file,
    /// and a record comparing against the other path would read its deletion as in
    /// step. So the record names this path and no start, and the team's text
    /// differs from it. The draft's own record is the mover's to carry, read before
    /// this runs.
    pub(crate) async fn write_overlay_tombstone(
        &self,
        domain: &str,
        actor: &str,
        desc: &EngramDescriptor,
        base_text: &str,
        read: &str,
    ) -> Result<Option<String>> {
        let state_dir = self.journal_state_dir()?;
        let record = EngramRecord {
            path: desc.path.clone(),
            // The path, not the base row's permalink, and this is forced
            // rather than chosen: the index holds one permalink per actor per
            // domain (`idx_engram_permalink_actor`), and a move writes a
            // tombstone at the source and an entry at the destination, both
            // inheriting the one permalink the base row carries. A tombstone
            // is not an engram and answers to no address - every reader finds
            // it by path and skips it - so the column holds the row's own
            // identity in this actor's dimension instead. The journal restore
            // rebuilds a tombstone the same way, so the two shapes stay one.
            permalink: desc.path.clone(),
            title: desc.title.clone(),
            engram_type: desc.engram_type.clone(),
            status: desc.status.clone(),
            recorded_at: None,
            valid_from: None,
            valid_to: None,
            timestamp: None,
            description: None,
            content: base_text.to_string(),
            metadata: Value::Object(serde_json::Map::new()),
            tags: Vec::new(),
            observations: Vec::new(),
            relations: Vec::new(),
            links: Vec::new(),
            stamp: virtual_stamp(base_text),
            actor: String::new(),
            tombstone: true,
        };
        let held = {
            let store = self.store.lock().await;
            store
                .overlay_entry(desc.domain_id, actor, &desc.path)
                .await?
                .is_some()
        };
        // `Some` is a change to the record, with what to put back if the row fails.
        let io = |source| EngineError::Io {
            path: format!("the draft start record of '{}'", desc.path),
            source,
        };
        let way_back = if held {
            let before =
                crate::draft_start::load(&state_dir, domain, actor, &desc.path).map_err(io)?;
            match before {
                Some(before) if before.from.as_deref() != Some(desc.path.as_str()) => {
                    let elsewhere = crate::draft_start::DraftStart {
                        from: Some(desc.path.clone()),
                        start: None,
                        start_sha256: None,
                        ..before.clone()
                    };
                    crate::draft_start::save(&state_dir, domain, actor, &elsewhere).map_err(io)?;
                    Some(Some(before))
                }
                _ => None,
            }
        } else {
            let start = self.fresh_tombstone_start(domain, &desc.path, read)?;
            match &start {
                Some(start) => crate::draft_start::save(&state_dir, domain, actor, start),
                None => crate::draft_start::clear(&state_dir, domain, actor, &desc.path),
            }
            .map_err(io)?;
            Some(None)
        };
        if let Err(e) = self
            .commit_overlay_row(desc.domain_id, actor, &record)
            .await
        {
            let put_back = match way_back {
                Some(Some(before)) => crate::draft_start::save(&state_dir, domain, actor, &before),
                Some(None) => crate::draft_start::clear(&state_dir, domain, actor, &desc.path),
                None => Ok(()),
            };
            if let Err(left) = put_back {
                tracing::warn!(
                    domain,
                    actor,
                    path = desc.path.as_str(),
                    "a deletion failed and the record of where it started could not be put \
                     back: {left}"
                );
            }
            return Err(e);
        }
        self.announce(Change::Engram(EngramChanged {
            domain: domain.to_string(),
            permalink: desc.permalink.clone(),
            path: desc.path.clone(),
            kind: ChangeKind::Deleted,
            from: None,
            checksum: None,
            actor: Some(actor.to_string()),
            draft_of: Some(actor.to_string()),
            audience: None,
        }));
        let mirrored = if self
            .deletion_shares_a_mirror(desc.domain_id, actor, &desc.path)
            .await?
        {
            crate::overlay_journal::journal_tombstone_beside_a_draft(
                &state_dir, domain, actor, &desc.path,
            )
        } else {
            crate::overlay_journal::journal_tombstone(&state_dir, domain, actor, &desc.path)
        };
        let warning = match mirrored {
            Ok(()) => None,
            Err(e) => Some(unmirrored(domain, actor, &desc.path, &e, true)),
        };
        if let Some(text) = &warning {
            tracing::warn!(domain, actor, path = desc.path.as_str(), "{text}");
        }
        Ok(warning)
    }

    /// The team's text at `path` for a new record: `Some(None)` when the snapshot
    /// does not hold the path, else the text as LF. `None` when nothing can be
    /// said, which is a domain with no base snapshot, or a key whose copy is
    /// missing or is not text. The caller then writes no record, which reads as
    /// "we cannot tell", where calling either of them absent would record a file
    /// the team has as a new file. A state file that does not parse is an error.
    ///
    /// **The path has to be a key of [`OriginState::files`]**, since on a disk that
    /// folds case [`read_base_file`] answers `Note.md` with `note.md`'s bytes. Asking
    /// only for a real key gives one answer on both disks.
    ///
    /// [`OriginState::files`]: crystalline_remote::state::OriginState::files
    /// [`read_base_file`]: crystalline_remote::state::read_base_file
    fn team_text_for_a_start(&self, domain: &str, path: &str) -> Result<Option<Option<String>>> {
        let dir = self.origin_state_dir(domain)?;
        let Some(state) = crystalline_remote::state::OriginState::load(&dir)? else {
            return Ok(None);
        };
        if !state.files.contains_key(path) {
            return Ok(Some(None));
        }
        let Some(bytes) = crystalline_remote::state::read_base_file(&dir, path)? else {
            tracing::warn!(
                domain,
                path,
                "the base snapshot has no copy of this file, so a draft of it has no known start"
            );
            return Ok(None);
        };
        match crystalline_core::utf8_to_lf(&bytes) {
            Ok(text) => Ok(Some(Some(text))),
            Err(_) => {
                tracing::warn!(
                    domain,
                    path,
                    "the base snapshot's copy of this file is not text, so a draft of it has no \
                     known start"
                );
                Ok(None)
            }
        }
    }

    /// The record of a new row at `path`: the team's text there, or a new file if
    /// the team has none. `None` where the snapshot cannot say, and no record is
    /// the honest answer, since `from: None` would call a file the team has a new
    /// one.
    pub(crate) fn fresh_start(
        &self,
        domain: &str,
        path: &str,
    ) -> Result<Option<crate::draft_start::DraftStart>> {
        Ok(self
            .team_text_for_a_start(domain, path)?
            .map(|text| crate::draft_start::DraftStart {
                path: path.to_string(),
                from: text.is_some().then(|| path.to_string()),
                start: text,
                start_sha256: None,
                shared: None,
                merged_at: None,
                merging: None,
                settling: None,
            }))
    }

    /// The record of a new row at `path` for a verb that read what it builds on.
    /// `from` and `start` come from that read, and the snapshot says only whether
    /// anything can be told and whether the team holds this path. The two can
    /// disagree in the moment a pull or a direct commit moves them, and for good
    /// after a folder write that failed, and the draft holds what she read.
    ///
    /// A read of a path the snapshot does not hold is one of two things, and the
    /// folder tells them apart: still there, it is a file nobody shared, so a new
    /// file. Gone, the team deleted what she read since she read it, and it stays a
    /// known start. On a case rename in that moment the folder's answer can differ
    /// by disk; one that keeps the address is refused by the address check anyway.
    pub(crate) fn start_from_read(
        &self,
        domain: &str,
        path: &str,
        read: Option<&str>,
    ) -> Result<Option<crate::draft_start::DraftStart>> {
        let Some(team) = self.team_text_for_a_start(domain, path)? else {
            return Ok(None);
        };
        let start = read.filter(|_| {
            team.is_some()
                || match self.content_source(domain) {
                    Ok(ContentSource::File { root }) => !join_rel(&root, path).exists(),
                    _ => false,
                }
        });
        Ok(Some(crate::draft_start::DraftStart {
            path: path.to_string(),
            from: start.map(|_| path.to_string()),
            start: start.map(|text| crystalline_core::to_lf(text).into_owned()),
            start_sha256: None,
            shared: None,
            merged_at: None,
            merging: None,
            settling: None,
        }))
    }

    /// The record of a new draft file at `path`, upload or deletion. `shown` is
    /// the digest of the folder's bytes the writer's view showed there, and the
    /// start is those bytes: what she replaced or deleted. The snapshot says only
    /// whether the team holds the path; a path it does not hold starts from no
    /// file, which a file in the folder nobody shared is too. `None` with no
    /// snapshot, where no record is the honest answer.
    ///
    /// The shown bytes and not the snapshot's digest: a pull or a commit can move
    /// the snapshot ahead of the folder, and a start taken from the snapshot then
    /// reads as in step over a file she never saw.
    ///
    /// An accepted cost: in the moment a pull has taken a deleted file out of the
    /// snapshot while the folder still shows it, an upload there reads as a new
    /// file, and its share puts the deleted file back. The snapshot alone cannot
    /// tell that from a file in the folder nobody shared. Nothing of a
    /// colleague's is overwritten.
    pub(crate) fn fresh_file_start(
        &self,
        domain: &str,
        path: &str,
        shown: Option<&str>,
    ) -> Result<Option<crate::draft_start::DraftFileStart>> {
        let dir = self.origin_state_dir(domain)?;
        let Some(state) = crystalline_remote::state::OriginState::load(&dir)? else {
            return Ok(None);
        };
        let start_sha = shown
            .filter(|_| state.files.contains_key(path))
            .map(str::to_string);
        Ok(Some(crate::draft_start::DraftFileStart {
            path: path.to_string(),
            start_sha,
            shared: None,
        }))
    }

    /// The team's spelling of the file `path` when it differs from `path` only
    /// by case, on a disk that may fold case: a key of the base snapshot, or a
    /// file in the folder beside it. There the two spellings are one file, and a
    /// share would write her bytes into the team's. `None` on a disk that keeps
    /// them apart, which [`folder_may_fold_case`] answers, and for a domain
    /// with no folder.
    pub(crate) fn team_case_twin(&self, domain: &str, path: &str) -> Result<Option<String>> {
        let Ok(ContentSource::File { root }) = self.content_source(domain) else {
            return Ok(None);
        };
        if !self.file_may_fold_case(domain, &root, path) {
            return Ok(None);
        }
        let folded = crystalline_core::fold_path_case(path);
        let twin = |name: &str| name != path && crystalline_core::fold_path_case(name) == folded;
        if let Some(state) =
            crystalline_remote::state::OriginState::load(&self.origin_state_dir(domain)?)?
            && let Some(key) = state.files.keys().find(|key| twin(key))
        {
            return Ok(Some(key.clone()));
        }
        let (parent, _) = path.rsplit_once('/').unwrap_or(("", path));
        let Ok(listed) = std::fs::read_dir(join_rel(&root, parent)) else {
            return Ok(None);
        };
        Ok(listed
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .map(|name| match parent {
                "" => name,
                parent => format!("{parent}/{name}"),
            })
            .find(|name| twin(name)))
    }

    /// Another spelling of the file `path` that `actor` drafts herself, differing
    /// only by case, where a disk a share writes to may fold case. On a state
    /// disk that folds case the two are one file of hers already; on one that
    /// keeps them apart both would stage, and one would land over the other.
    pub(crate) fn own_case_twin(
        &self,
        domain: &str,
        state_dir: &Path,
        actor: &str,
        path: &str,
    ) -> Result<Option<String>> {
        let folded = crystalline_core::fold_path_case(path);
        let read = crate::overlay_files::actor_entries(state_dir, domain, actor);
        let Some(own) = read
            .entries
            .into_iter()
            .map(|entry| entry.path)
            .find(|other| other != path && crystalline_core::fold_path_case(other) == folded)
        else {
            return Ok(None);
        };
        let may_fold = match self.content_source(domain) {
            Ok(ContentSource::File { root }) => self.file_may_fold_case(domain, &root, path),
            _ => true,
        };
        Ok(may_fold.then_some(own))
    }

    /// Whether two spellings of the file `path` may be one file somewhere a
    /// share writes it: the domain's folder `root`, or the folder a share stages
    /// its tree in under the origin state. Either one folding is enough for a
    /// share to write one spelling over the other. A folder that cannot say
    /// counts as folding ([`folder_may_fold_case`]).
    pub(crate) fn file_may_fold_case(&self, domain: &str, root: &Path, path: &str) -> bool {
        if folder_may_fold_case(root, path) {
            return true;
        }
        match self.origin_state_dir(domain) {
            Ok(state_dir) => folder_may_fold_case(
                &state_dir,
                &format!("{}/{path}", crate::share_staging::OVERLAY_STAGING_DIR),
            ),
            Err(_) => true,
        }
    }

    /// The record of a new tombstone at `path`, whose `from` is always its path.
    fn fresh_tombstone_start(
        &self,
        domain: &str,
        path: &str,
        read: &str,
    ) -> Result<Option<crate::draft_start::DraftStart>> {
        Ok(self
            .start_from_read(domain, path, Some(read))?
            .map(|start| crate::draft_start::DraftStart {
                from: Some(path.to_string()),
                ..start
            }))
    }

    /// Whether this actor's deletion at `path` stands beside a draft of theirs at
    /// another spelling of it. That draft may be mirrored in the very file `path`
    /// names, where a folder-only case move leaves it on a disk that folds case,
    /// and the mirror is the one copy a rebuild can bring it back from. So writing
    /// or ending such a deletion touches its sidecar and nothing else.
    pub(crate) async fn deletion_shares_a_mirror(
        &self,
        domain_id: DomainId,
        actor: &str,
        path: &str,
    ) -> Result<bool> {
        let store = self.store.lock().await;
        let is_deletion = store
            .overlay_entry(domain_id, actor, path)
            .await?
            .is_some_and(|entry| entry.tombstone);
        if !is_deletion {
            return Ok(false);
        }
        let folded = crystalline_core::fold_path_case(path);
        Ok(store
            .overlay_entries(domain_id, actor)
            .await?
            .iter()
            .any(|entry| {
                !entry.tombstone
                    && entry.path != path
                    && crystalline_core::fold_path_case(&entry.path) == folded
            }))
    }

    /// The row half of both overlay writers, in one transaction: the row, its
    /// chunks (none for a tombstone) and the forward references it settles.
    pub(crate) async fn commit_overlay_row(
        &self,
        domain_id: DomainId,
        actor: &str,
        record: &EngramRecord,
    ) -> Result<()> {
        let store = self.store.lock().await;
        let tx = store.begin().await?;
        let written = async {
            let id = store.upsert_overlay(domain_id, actor, record).await?;
            let chunks = if record.tombstone {
                Vec::new()
            } else {
                chunk_engram(
                    &record.title,
                    record.description.as_deref(),
                    &record.content,
                    &self.chunk_params,
                )
            };
            store.replace_chunks(id, &chunks).await?;
            // This author's own rows, re-resolved in this author's own view -
            // and the base resolvers deliberately NOT run here. They resolve
            // against the base alone, so they could never bind what a draft
            // write just created, and running them first would settle the new
            // draft's links onto base rows before the author's own rows got
            // their preference. There is nothing for them to do either way: an
            // overlay write adds no base row.
            store.reresolve_actor_references(domain_id, actor).await?;
            Ok::<(), EngineError>(())
        }
        .await;
        match written {
            Ok(()) => {
                tx.commit().await?;
                Ok(())
            }
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
        }
    }

    /// Run the convergence pass over every draft of a domain, with no pull in
    /// front of it: end what has landed, merge what merges, and leave the rest
    /// standing (see `Engine::converge_pulled_overlays`). A conflict is not
    /// stored, so this changes none by itself: it is read from what stands.
    ///
    /// Takes the domain's origin lock, which the inner pass deliberately does
    /// not: every other writer of the convergence record - the two pull paths,
    /// a share, a withdrawal and a resolution - is already inside it, and the
    /// record is saved as one whole struct, so a writer outside the lock could
    /// load it before somebody else's edit and save over it afterwards. This is
    /// the one entry point with no caller holding the lock for it, so it takes
    /// it itself.
    pub async fn converge_overlays(&self, domain: &str) -> Result<ConvergenceReport> {
        let lock = self.origin_lock(domain);
        let _guard = lock.lock().await;
        self.converge_pulled_overlays(domain, &[]).await
    }

    /// The convergence pass a pull runs, given the paths that pull applied.
    ///
    /// **Where it runs.** After every pull that advanced the base: the engine's
    /// own pull path ([`Engine::origin_update_one`]), which is the poller's too
    /// (`origin_poll_tick` decides which domains are due and delegates the pull
    /// here, so polling and on-demand updating stay one code path), and the
    /// pull a share of a reviewing domain opens with
    /// ([`Engine::overlay_share_tree`]) - that pull advances the base like any
    /// other, and a draft the team has since merged would otherwise be proposed
    /// straight back at them. And after a direct commit of a reviewing domain
    /// ([`Engine::origin_share`]'s `Committed` arm): that commit advanced the
    /// base itself, so no later pull would run this, and the actor's drafts
    /// have to become the folder the moment the commit lands.
    ///
    /// **What it asks.** Every row of every person, whatever the pull applied,
    /// through the one decision ([`crate::draft_merge::next_step`]) and the same
    /// reading of rows, records and the base SNAPSHOT the conflict list uses
    /// ([`Engine::draft_conflicts`]), so the pass and the gates never answer one
    /// row two ways. The snapshot under the state directory, not the files
    /// beside it, for the reason [`crate::share_staging::build`] reads the same
    /// copies: a stray direct edit of the reviewed folder is nobody's draft.
    ///
    /// - A row that has landed ends, with the tombstone half of its move first.
    /// - A row that merges takes the merge, and then its start moves to the
    ///   team's text (`Engine::take_merge` says what leaves it instead).
    /// - Everything else stands as it is: in step, or a conflict, which is read
    ///   from what stands and never stored. A row with no record is a draft from
    ///   before the record: it ends when it has landed, and is otherwise left.
    ///
    /// **A base path the pull RENAMED takes a plain draft with it** (ruling: the
    /// draft moves with the base rather than clearing, because the draft's
    /// content still applies - the team filed the same page under a new name).
    /// The signal is the address plus the deletion: the pull removed the base at
    /// the draft's path and a page it applied now answers to the address that
    /// draft holds ([`pulled_addresses`], by the address rule the conflict list
    /// reads). Row and mirror move as ONE, through
    /// [`Engine::move_draft_with_the_base`], and the draft is then decided at its
    /// new path like any other. A destination this actor is already drafting at
    /// is never written over, and a draft she moved herself does not follow:
    /// the team renaming her source reads as its address taken.
    ///
    /// **The record beside the journal** keeps `cleared`, the proposal owners
    /// and the file conflicts. Row conflicts are no longer written there; the
    /// row paths it still lists are drafts from before the record, a frozen list
    /// the conflict list reads, so a record this pass cannot read is left as it
    /// is rather than saved over.
    ///
    /// A domain that takes changes directly returns at the first line and
    /// touches nothing - no store read, no base file, no journal beyond the
    /// one mark that says a fold of it stopped part way. While that mark
    /// stands the pass runs as in review mode, so the drafts the fold left
    /// can still merge ([`Engine::drafts_stay_open`]).
    async fn converge_pulled_overlays(
        &self,
        domain: &str,
        touched: &[String],
    ) -> Result<ConvergenceReport> {
        self.converge_overlays_of(domain, touched, None).await
    }

    /// Add to the frozen list every draft from before the record, row or file,
    /// whose team file the pull that applied `touched` deleted
    /// ([`deleted_under_old_drafts`]). Nothing else will ever say the team held
    /// it, and its share would bring the file back.
    ///
    /// Asked straight after the pull, under the origin lock its caller holds,
    /// before the sync and before the pass: a sync that fails, or a pass that
    /// stops at an earlier person's drafts, must not let the deletion go
    /// unlearned, since the next pull no longer names it. A list that cannot
    /// be read is left as it is; the gate then refuses those drafts. Nothing
    /// here fails the pull.
    pub(super) async fn learn_old_draft_deletions(&self, domain: &str, touched: &[String]) {
        if touched.is_empty() || !self.drafts_stay_open(domain) {
            return;
        }
        let (Ok(journal_dir), Ok(state_dir)) =
            (self.journal_state_dir(), self.origin_state_dir(domain))
        else {
            return;
        };
        let Ok(Some(state)) = crystalline_remote::state::OriginState::load(&state_dir) else {
            return;
        };
        let Some(mut record) = self.convergence_to_change(&journal_dir, domain) else {
            return;
        };
        let rows: Vec<(String, Vec<StoredEngram>)> = {
            let store = self.store.lock().await;
            let Ok(Some(domain_id)) = store.domain_id(domain).await else {
                return;
            };
            let mut rows = Vec::new();
            for (actor, _) in store.overlay_counts(domain_id).await.unwrap_or_default() {
                let entries = store
                    .overlay_entries(domain_id, &actor)
                    .await
                    .unwrap_or_default();
                rows.push((actor, entries));
            }
            rows
        };
        let files = self.overlay_domain_files(domain);
        let touched: HashSet<&str> = touched.iter().map(String::as_str).collect();
        let mut actors: BTreeSet<String> = rows.iter().map(|(actor, _)| actor.clone()).collect();
        actors.extend(files.per_actor.keys().cloned());
        let mut added = false;
        for actor in actors {
            let entries = rows
                .iter()
                .find(|(held, _)| *held == actor)
                .map(|(_, entries)| entries.as_slice())
                .unwrap_or_default();
            let own_files = files
                .per_actor
                .get(&actor)
                .map(|read| read.entries.as_slice())
                .unwrap_or_default();
            let deleted = deleted_under_old_drafts(
                &journal_dir,
                domain,
                &actor,
                entries,
                own_files,
                &touched,
                &state,
            );
            if deleted.is_empty() {
                continue;
            }
            let listed = record.conflicts.entry(actor).or_default();
            for path in deleted {
                if !listed.contains(&path) {
                    listed.push(path);
                    added = true;
                }
            }
        }
        if added {
            self.save_convergence(&journal_dir, domain, &record);
        }
    }

    /// [`Engine::converge_pulled_overlays`] for one actor's drafts and files
    /// only, when `only` names them, so a caller who asked about their own
    /// drafts writes nobody else's. The convergence record keeps the other
    /// actors' entries and its `cleared` count as they stand.
    pub(super) async fn converge_overlays_of(
        &self,
        domain: &str,
        touched: &[String],
        only: Option<&str>,
    ) -> Result<ConvergenceReport> {
        if !self.drafts_stay_open(domain) {
            return Ok(ConvergenceReport::default());
        }
        if self.take_failed_convergence() {
            return Err(EngineError::Internal(
                "the convergence pass failed (test seam)".to_string(),
            ));
        }
        let Ok((_, root, state_dir)) = self.origin_spec_for_domain(domain) else {
            // A reviewing domain with no origin has no base snapshot to
            // converge against. Nothing to do and nothing to report.
            return Ok(ConvergenceReport::default());
        };
        // The read-only id lookup, never an upserting one: a domain this index
        // has never been told about holds no drafts, and asking must not
        // register one.
        let (domain_id, mut held) = {
            let store = self.store.lock().await;
            let Some(domain_id) = store.domain_id(domain).await? else {
                return Ok(ConvergenceReport::default());
            };
            let mut held: Vec<ActorHolding> = Vec::new();
            for (actor, _) in store.overlay_counts(domain_id).await? {
                let entries = store.overlay_entries(domain_id, &actor).await?;
                held.push(ActorHolding {
                    actor,
                    entries,
                    files: Vec::new(),
                });
            }
            (domain_id, held)
        };
        // The files beside the rows, and the actor set is their UNION: an actor
        // holding nothing but files is in no `overlay_counts` answer, so a pass
        // drawn from the rows alone would never look at their files at all -
        // neither to clear one the team has caught up with nor to record the
        // conflict when it has not.
        //
        // A files overlay that could not be read is not an empty one, so this
        // pass leaves those actors' files exactly where they stand rather than
        // reporting them settled; the rows still converge, and the next pull
        // looks again.
        {
            let files = self.overlay_domain_files(domain);
            for (actor, read) in files.per_actor {
                if files.unreadable || read.unreadable {
                    tracing::warn!(
                        domain,
                        actor = actor.as_str(),
                        "the files '{actor}' has drafted could not be listed, so this pull \
                         converged their rows and left their files where they stand"
                    );
                    continue;
                }
                match held.iter_mut().find(|holding| holding.actor == actor) {
                    Some(holding) => holding.files = read.entries,
                    None => held.push(ActorHolding {
                        actor,
                        entries: Vec::new(),
                        files: read.entries,
                    }),
                }
            }
        }
        // **Two state directories, and they are not interchangeable.**
        // `state_dir` above is this domain's own origin state, which is where
        // the base snapshot's copies live; `journal_dir` is the machine's
        // overlay root, which is where the drafts and their files live. A read
        // of one under the other finds nothing and says so quietly.
        let journal_dir = self.journal_state_dir()?;
        // Read strictly: its old row conflicts are a frozen list a gate reads for
        // drafts from before the record, and a lenient read of a broken file
        // saved back whole would empty it. A record that cannot be read is left
        // as it is, and this pass reports without saving.
        let mut record = match crate::overlay_journal::journal_record_strict(&journal_dir, domain) {
            Ok(record) => Some(record),
            Err(e) => {
                tracing::warn!(
                    domain,
                    "the convergence record could not be read, so this pass leaves it as it \
                     is: {e}"
                );
                None
            }
        };
        // A file conflict nobody holds any more is not a conflict. Row paths are
        // no longer written here: what stands at them is read from the rows.
        if let Some(record) = record.as_mut() {
            prune_settled_file_conflicts(record, &held);
        }
        // Narrowed only now, so the prune above still sees every actor's files.
        if let Some(only) = only {
            held.retain(|holding| holding.actor == only);
        }
        let state = crystalline_remote::state::OriginState::load(&state_dir)?;
        if held
            .iter()
            .all(|holding| holding.entries.is_empty() && holding.files.is_empty())
            || state.is_none()
        {
            let report = ConvergenceReport {
                cleared: 0,
                diverged: 0,
                merged: 0,
            };
            if let Some(mut record) = record {
                if only.is_none() {
                    record.cleared = 0;
                }
                self.save_convergence(&journal_dir, domain, &record);
            }
            return Ok(report);
        }
        let state = state.expect("a pass with no snapshot returned above");
        let touched: HashSet<&str> = touched.iter().map(String::as_str).collect();
        let addresses = pulled_addresses(&state_dir, &touched)?;

        let mut cleared = 0u64;
        let mut merged = 0u64;
        // The drafts this pass ended, announced when it ends or stops, collapsed.
        let mut pending = PendingAnnouncements::new(self);
        for ActorHolding {
            actor,
            entries,
            files,
        } in &held
        {
            // Named here because convergence answers to nobody: it is a
            // comparison of the base snapshot against each actor's entries, so
            // it reads BOTH sides raw and never through a projection of one
            // over the other. The view is the writer that ends, moves and merges
            // a draft, which is why it screens nothing.
            let view = DomainView::for_actor(self, domain, &HashSet::new(), actor)?;
            view.collect_drops();
            // A merged text of hers a crash left half saved takes the start
            // that goes with what her row holds, before anything reads it.
            self.finish_settling(domain, domain_id, actor, entries)
                .await;
            // What her proposals hold, settled before anything reads her
            // records: a merged one moves the start of every row it carried.
            let ends = self
                .settle_shared_texts(domain, actor, entries, &state, &root)
                .await;
            let own: HashSet<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
            // First the renames the pull brought in: a plain draft follows its
            // file to where the team moved it, and is decided there below.
            let mut followed = false;
            for entry in entries {
                let start = match crate::draft_start::load(&journal_dir, domain, actor, &entry.path)
                {
                    Ok(start) => start,
                    // A broken record is never read as none. The decision
                    // below refuses this actor's rows for the same reason.
                    Err(_) => continue,
                };
                let Some(dest) = settle_overlay_entry(
                    entry,
                    start.as_ref(),
                    state.files.contains_key(&entry.path),
                    &touched,
                    &addresses,
                    &own,
                ) else {
                    continue;
                };
                followed = true;
                match self
                    .move_draft_with_the_base(domain, domain_id, actor, &state_dir, entry, &dest)
                    .await
                {
                    // The rename carried her own words: the draft is the folder.
                    Ok(true) => cleared += 1,
                    Ok(false) => {}
                    Err(e) => tracing::warn!(
                        domain,
                        actor = actor.as_str(),
                        path = entry.path.as_str(),
                        "the base moved to '{dest}' and this draft could not follow it, so it \
                         stands where it was: {e}"
                    ),
                }
            }
            pending.push_drops_from(domain, &view);
            let rows = if followed {
                let store = self.store.lock().await;
                store.overlay_entries(domain_id, actor).await?
            } else {
                entries.clone()
            };
            if !entries.is_empty() {
                let reading = self
                    .read_drafts(domain, domain_id, actor, rows, &root, &state_dir, &state)
                    .await;
                match reading {
                    Ok(mut reading) => {
                        let settled = self
                            .settle_drafts(&view, domain, domain_id, actor, &mut reading, &ends)
                            .await;
                        // What ended before an error is announced all the same.
                        pending.push_drops_from(domain, &view);
                        let settled = settled?;
                        cleared += settled.cleared;
                        merged += settled.merged;
                    }
                    // Nothing of hers is decided on a record that cannot be
                    // read. Her rows stand, and the gates refuse the same way.
                    Err(e) => tracing::warn!(
                        domain,
                        actor = actor.as_str(),
                        "the drafts of '{actor}' were not converged: {e}"
                    ),
                }
            }
            pending.push_drops_from(domain, &view);
            // And their files: one whose bytes the team now holds, or whose
            // deletion the team made too, has landed and ends. Everything else
            // stands, in step or a conflict the gates read; a file never merges.
            for file in files {
                match self
                    .settle_overlay_file(&journal_dir, &root, domain, actor, file, &state)
                    .await
                {
                    Ok(true) => cleared += 1,
                    Ok(false) => {}
                    // As for a page: nothing of hers is decided on a record
                    // that cannot be read, and the error is hers, not the
                    // caller's whose pull or share ran this pass.
                    Err(e) => tracing::warn!(
                        domain,
                        actor = actor.as_str(),
                        "a draft file of '{actor}' was not converged: {e}"
                    ),
                }
            }
            // Once this actor's entries have settled, their references are read
            // again against what they hold now: a draft this pass ended takes
            // its address back to the base row at that path, and one that moved
            // with a renamed base carries its links to the new name. This is
            // the spec's "re-resolved on the next convergence pass", and it is
            // the one pass that sees every one of an actor's rows at once.
            if !entries.is_empty() {
                let store = self.store.lock().await;
                store.reresolve_actor_references(domain_id, actor).await?;
            }
        }
        drop(pending);
        // What stands now, read the way the gates read it.
        let mut diverged = 0u64;
        for holding in held
            .iter()
            .filter(|holding| !holding.entries.is_empty() || !holding.files.is_empty())
        {
            match self.draft_conflicts(domain, &holding.actor).await {
                Ok(conflicts) => diverged += conflicts.len() as u64,
                Err(e) => tracing::warn!(
                    domain,
                    actor = holding.actor.as_str(),
                    "the conflicts of '{}' could not be counted: {e}",
                    holding.actor
                ),
            }
        }
        if let Some(mut record) = record {
            if only.is_none() {
                record.cleared = cleared;
            }
            self.save_convergence(&journal_dir, domain, &record);
        }
        Ok(ConvergenceReport {
            cleared,
            diverged,
            merged,
        })
    }

    /// Decide each of one actor's rows and act on it: a landed draft ends with
    /// the tombstone half of its move, and a draft that merges takes the merge.
    /// Everything else stands as it is: in step, or a conflict the gates read.
    ///
    /// A tombstone half is never decided alone: its draft stands for both, and
    /// an old pair's tombstone the team deleted would otherwise go and leave a
    /// draft that reads as a new file.
    ///
    /// The decision is made on the rows as this pass read them, with no lock;
    /// every write and every drop that acts on it re-reads its row under that
    /// row's draft lock and leaves a row that changed in between for the next
    /// pass, so a writer that came in meanwhile never loses its text.
    ///
    /// `ends` names the drafts whose case move a merged proposal of hers landed
    /// (`Engine::settle_shared_texts`): each ends with its tombstone, by the
    /// same locked re-read as any landed draft.
    async fn settle_drafts(
        &self,
        view: &DomainView<'_>,
        domain: &str,
        domain_id: DomainId,
        actor: &str,
        reading: &mut draft_conflicts::Reading<'_>,
        ends: &HashSet<String>,
    ) -> Result<Settled> {
        let mut settled = Settled::default();
        for i in 0..reading.rows.len() {
            if reading.is_old_half(i) {
                continue;
            }
            if !reading.rows[i].tombstone && ends.contains(&reading.rows[i].path) {
                settled.cleared += self
                    .end_draft(view, domain, domain_id, actor, reading, i)
                    .await?;
                continue;
            }
            let (decision, team) = reading.decide(i)?;
            match decision {
                draft_conflicts::Decision::Landed
                | draft_conflicts::Decision::Step(DraftStep::Landed) => {
                    settled.cleared += self
                        .end_draft(view, domain, domain_id, actor, reading, i)
                        .await?;
                }
                draft_conflicts::Decision::Step(DraftStep::Take { text, edited }) => {
                    let taken = self
                        .take_merge(
                            view, domain, domain_id, actor, reading, i, &team, text, edited,
                        )
                        .await?;
                    if taken == Taken::Left {
                        continue;
                    }
                    if taken == Taken::Wrote {
                        settled.merged += 1;
                    }
                    // A merge equal to the team's text has landed.
                    let team = reading.team(i)?;
                    if has_landed(&reading.sides(i, &team)) {
                        settled.cleared += self
                            .end_draft(view, domain, domain_id, actor, reading, i)
                            .await?;
                    }
                }
                draft_conflicts::Decision::NotAsked
                | draft_conflicts::Decision::AddressTaken { .. }
                | draft_conflicts::Decision::NoRecord
                | draft_conflicts::Decision::Step(DraftStep::InStep | DraftStep::Conflict(_)) => {}
            }
        }
        Ok(settled)
    }

    /// Save each of `actor`'s records that still carries the mark of a merged
    /// text of hers ([`crate::draft_start::DraftStart::as_settled`]) as it
    /// reads over the row, under the row's draft lock, so the mark does not
    /// outlive the crash that left it. Nothing here fails the pass: a record
    /// that cannot be read or saved keeps its mark, which reads the same.
    async fn finish_settling(
        &self,
        domain: &str,
        domain_id: DomainId,
        actor: &str,
        entries: &[StoredEngram],
    ) {
        let Ok(journal_dir) = self.journal_state_dir() else {
            return;
        };
        for entry in entries.iter().filter(|entry| !entry.tombstone) {
            let marked = crate::draft_start::load(&journal_dir, domain, actor, &entry.path)
                .ok()
                .flatten()
                .is_some_and(|record| record.settling.is_some());
            if !marked {
                continue;
            }
            let finished = async {
                let lock = self.draft_lock(domain, actor, &entry.path)?;
                let _guard = lock.lock().await;
                let row = {
                    let store = self.store.lock().await;
                    store.overlay_entry(domain_id, actor, &entry.path).await?
                };
                let record = crate::draft_start::load(&journal_dir, domain, actor, &entry.path)
                    .map_err(|source| EngineError::Io {
                        path: format!("the draft start record of '{}'", entry.path),
                        source,
                    })?;
                if let (Some(row), Some(record)) = (row, record)
                    && record.settling.is_some()
                {
                    self.save_start(domain, actor, &record.as_settled(&row.content))?;
                }
                Ok::<(), EngineError>(())
            };
            if let Err(e) = finished.await {
                tracing::warn!(
                    domain,
                    actor,
                    path = entry.path.as_str(),
                    "a merged text's start could not be saved; it reads the same until it is: {e}"
                );
            }
        }
    }

    /// Settle each of `actor`'s records that names a proposal by what became of
    /// it ([`settle_shared`]), before her rows are read for the decision, so
    /// the decision, the move pairs and the renames all read the settled
    /// records.
    ///
    /// - A proposal still in the chain, in any status: left as it is.
    /// - Merged: a draft starts from what the proposal held, at the key of the
    ///   snapshot that holds the team's text for it ([`merged_key`]), so a
    ///   reviewer's change merges as theirs and a later edit of hers merges
    ///   against what the branch held. A tombstone starts from nothing at its
    ///   own path, and a draft of hers that started there and that the
    ///   proposal did not carry starts nowhere: the deletion that merged was
    ///   hers, as after a direct commit of only that half.
    /// - Anything else: the record forgets the proposal and keeps its start.
    ///
    /// **Her case move on a disk that folds case** lands at the spelling the
    /// team has, so the snapshot holds no key at her path, and the start moved
    /// to the shared text would leave the move in step for good. When her row
    /// is still what the proposal held, the merge carried all of it: the record
    /// is left as it is and the draft is answered, to end with its tombstone
    /// under the same locked re-read as any landed draft. Should that end not
    /// happen, the next pass settles it again. A row she edited since merges
    /// from the key the team holds.
    ///
    /// Each record is saved under its draft lock, and only when it is still the
    /// one read. Nothing here fails the pass: a record that cannot be read or
    /// saved stays, and the next pass settles it.
    async fn settle_shared_texts(
        &self,
        domain: &str,
        actor: &str,
        entries: &[StoredEngram],
        state: &crystalline_remote::state::OriginState,
        root: &Path,
    ) -> HashSet<String> {
        let mut ends = HashSet::new();
        let Ok(journal_dir) = self.journal_state_dir() else {
            return ends;
        };
        let load = |path: &str| {
            crate::draft_start::load(&journal_dir, domain, actor, path)
                .ok()
                .flatten()
        };
        // A broken record is never read as none: the decision refuses it.
        let mut held: Vec<(&StoredEngram, crate::draft_start::DraftStart)> = entries
            .iter()
            .filter_map(|entry| Some((entry, load(&entry.path)?)))
            .filter(|(_, record)| record.shared.is_some())
            .collect();
        // Drafts first, and which proposal carried each, read before any is
        // settled: a tombstone's rule leaves the drafts of its own proposal be.
        held.sort_by_key(|(entry, _)| entry.tombstone);
        let carried: HashSet<(String, u64)> = held
            .iter()
            .filter(|(entry, _)| !entry.tombstone)
            .filter_map(|(entry, record)| {
                Some((entry.path.clone(), record.shared.as_ref()?.proposal))
            })
            .collect();
        for (entry, record) in &held {
            let Some(shared) = record.shared.clone() else {
                continue;
            };
            let fate = settle_shared(record, entry.tombstone, state);
            let settled = match fate {
                SharedFate::Open => continue,
                SharedFate::Ended => crate::draft_start::DraftStart {
                    shared: None,
                    ..record.clone()
                },
                SharedFate::Merged if entry.tombstone => crate::draft_start::DraftStart {
                    from: Some(entry.path.clone()),
                    start: shared.text.clone(),
                    start_sha256: None,
                    shared: None,
                    ..record.clone()
                },
                SharedFate::Merged => {
                    // A folder that cannot say does not fold here, so a case
                    // move is never read as landed on a guess.
                    let folds_case = page_folds_case(root, &entry.path);
                    let key = merged_key(
                        &entry.path,
                        record.from.as_deref(),
                        &state.files,
                        folds_case,
                    );
                    let hers = shared.text.as_deref().is_some_and(|text| {
                        crystalline_core::frontmatter::same_but_generated(
                            text,
                            &crystalline_core::to_lf(&entry.content),
                        )
                    });
                    if folds_case && key != entry.path && hers {
                        ends.insert(entry.path.clone());
                        continue;
                    }
                    crate::draft_start::DraftStart {
                        from: Some(key.to_string()),
                        start: shared.text.clone(),
                        start_sha256: None,
                        shared: None,
                        ..record.clone()
                    }
                }
            };
            let saved = self
                .save_start_as_read(domain, actor, record, &settled)
                .await;
            if !(saved && entry.tombstone && fate == SharedFate::Merged) {
                continue;
            }
            // Her deletion merged: a draft that started there and that the
            // proposal did not carry starts nowhere now.
            for draft in entries.iter().filter(|draft| !draft.tombstone) {
                // A guard for a race: drafts are settled first, so a draft its
                // own proposal carried no longer starts here unless its save was
                // skipped this pass, and then the next pass settles it again.
                if carried.contains(&(draft.path.clone(), shared.proposal)) {
                    continue;
                }
                let Some(start) = load(&draft.path) else {
                    continue;
                };
                if start.from.as_deref() != Some(entry.path.as_str()) {
                    continue;
                }
                let freed = crate::draft_start::DraftStart {
                    from: None,
                    start: None,
                    start_sha256: None,
                    ..start.clone()
                };
                self.save_start_as_read(domain, actor, &start, &freed).await;
            }
        }
        ends
    }

    /// Save `settled` over `actor`'s record `read`, under that row's draft lock
    /// and only when the record is still `read`. Answers whether it was saved; a
    /// record somebody changed since is left for the next pass, and a failure
    /// is warned about.
    async fn save_start_as_read(
        &self,
        domain: &str,
        actor: &str,
        read: &crate::draft_start::DraftStart,
        settled: &crate::draft_start::DraftStart,
    ) -> bool {
        let saved = async {
            let lock = self.draft_lock(domain, actor, &read.path)?;
            let _guard = lock.lock().await;
            let journal_dir = self.journal_state_dir()?;
            let now = crate::draft_start::load(&journal_dir, domain, actor, &read.path).map_err(
                |source| EngineError::Io {
                    path: format!("the draft start record of '{}'", read.path),
                    source,
                },
            )?;
            if now.as_ref() != Some(read) {
                return Ok(false);
            }
            self.save_start(domain, actor, settled)?;
            Ok::<bool, EngineError>(true)
        };
        match saved.await {
            Ok(saved) => saved,
            Err(e) => {
                tracing::warn!(
                    domain,
                    actor,
                    path = read.path.as_str(),
                    "what a proposal held of this draft could not be settled; the next pass \
                     tries again: {e}"
                );
                false
            }
        }
    }

    /// End row `i` of a reading, and the tombstone half of its move first, so
    /// a crash between the two never leaves a tombstone standing alone over a
    /// move that landed. Answers how many rows went. Each goes only if it is
    /// still what the pass read ([`Engine::drop_as_read`]).
    ///
    /// A half by record ends with its draft: the decision that landed the draft
    /// asked where it started. An old pair was paired by a guess and its draft
    /// landed with no word about where it started, so while the team still
    /// holds the tombstone's path the pair stands together, as the one conflict
    /// the conflict list names at the draft.
    async fn end_draft(
        &self,
        view: &DomainView<'_>,
        domain: &str,
        domain_id: DomainId,
        actor: &str,
        reading: &mut draft_conflicts::Reading<'_>,
        i: usize,
    ) -> Result<u64> {
        let half = if reading.rows[i].tombstone {
            None
        } else {
            reading.half_of(i)
        };
        if let Some(t) = half
            && reading.is_old_half(t)
            && !matches!(reading.team(t)?.at_path, draft_conflicts::Held::Absent)
        {
            return Ok(0);
        }
        let half_dropped = match half {
            Some(t) => self
                .drop_as_read(view, domain, domain_id, actor, reading, t)
                .await?
                .then_some(t),
            None => None,
        };
        if self
            .drop_as_read(view, domain, domain_id, actor, reading, i)
            .await?
        {
            return Ok(1 + u64::from(half_dropped.is_some()));
        }
        // The draft changed after its half went, so the move stands: the half
        // comes back as it was read. Left gone, her old path would read as a
        // team file holding her address on a disk that folds case.
        if let Some(t) = half_dropped {
            self.put_half_back(domain, domain_id, actor, reading, t)
                .await;
        }
        Ok(0)
    }

    /// Write tombstone `t` of a reading back, row, mirror and record, under its
    /// draft lock, when nothing of hers stands at its path. A failure is warned
    /// about and leaves the draft standing alone, which the next pass decides
    /// again with nothing lost.
    async fn put_half_back(
        &self,
        domain: &str,
        domain_id: DomainId,
        actor: &str,
        reading: &draft_conflicts::Reading<'_>,
        t: usize,
    ) {
        let row = &reading.rows[t];
        let put = async {
            let lock = self.draft_lock(domain, actor, &row.path)?;
            let _guard = lock.lock().await;
            let held = {
                let store = self.store.lock().await;
                store.overlay_entry(domain_id, actor, &row.path).await?
            };
            if held.is_some() {
                return Ok(());
            }
            let engram = parse_engram(&row.content)
                .map_err(|e| EngineError::Invalid(format!("the deleted text: {e}")))?;
            let mut record =
                EngramRecord::from_engram(&engram, &row.path, virtual_stamp(&row.content));
            record.permalink = row.path.clone();
            record.content = row.content.clone();
            record.tags = Vec::new();
            record.observations = Vec::new();
            record.relations = Vec::new();
            record.links = Vec::new();
            record.tombstone = true;
            if let Some(start) = &reading.records[t] {
                self.save_start(domain, actor, start)?;
            }
            self.commit_overlay_row(domain_id, actor, &record).await?;
            let state_dir = self.journal_state_dir()?;
            let mirrored = if self
                .deletion_shares_a_mirror(domain_id, actor, &row.path)
                .await?
            {
                crate::overlay_journal::journal_tombstone_beside_a_draft(
                    &state_dir, domain, actor, &row.path,
                )
            } else {
                crate::overlay_journal::journal_tombstone(&state_dir, domain, actor, &row.path)
            };
            if let Err(e) = mirrored {
                let text = unmirrored(domain, actor, &row.path, &e, true);
                tracing::warn!(domain, actor, path = row.path.as_str(), "{text}");
            }
            self.announce(Change::Engram(EngramChanged {
                domain: domain.to_string(),
                permalink: row.path.clone(),
                path: row.path.clone(),
                kind: ChangeKind::Deleted,
                from: None,
                checksum: None,
                actor: Some(actor.to_string()),
                draft_of: Some(actor.to_string()),
                audience: None,
            }));
            Ok::<(), EngineError>(())
        };
        if let Err(e) = put.await {
            tracing::warn!(
                domain,
                actor,
                path = row.path.as_str(),
                "the deletion half of a move that did not end could not be put back; the \
                 draft stands alone until the next pass: {e}"
            );
        }
    }

    /// Drop row `i` of a reading under its draft lock, and only when the row and
    /// its record are still what the pass decided on. A row somebody wrote in
    /// the meantime is left, and the next pass decides it again. Answers
    /// whether it went.
    async fn drop_as_read(
        &self,
        view: &DomainView<'_>,
        domain: &str,
        domain_id: DomainId,
        actor: &str,
        reading: &draft_conflicts::Reading<'_>,
        i: usize,
    ) -> Result<bool> {
        self.take_convergence_drop_hold().await;
        let row = &reading.rows[i];
        let lock = self.draft_lock(domain, actor, &row.path)?;
        let _guard = lock.lock().await;
        if !self
            .still_as_read(view, domain_id, actor, row, reading.records[i].as_ref())
            .await?
        {
            tracing::warn!(
                domain,
                actor,
                path = row.path.as_str(),
                "a draft that had landed changed while the pass ran, so it stands; the next \
                 pass looks again"
            );
            return Ok(false);
        }
        view.drop(domain_id, &row.path).await?;
        Ok(true)
    }

    /// Whether `actor`'s row at `row.path` and its record still say what this
    /// pass read. Asked under the row's draft lock. A record that cannot be
    /// read is not the record the pass read.
    async fn still_as_read(
        &self,
        view: &DomainView<'_>,
        domain_id: DomainId,
        actor: &str,
        row: &StoredEngram,
        record: Option<&crate::draft_start::DraftStart>,
    ) -> Result<bool> {
        let now = {
            let store = self.store.lock().await;
            store.overlay_entry(domain_id, actor, &row.path).await?
        };
        let same_row = now
            .as_ref()
            .is_some_and(|now| now.tombstone == row.tombstone && now.content == row.content);
        // Read as the reading read it: a merged text of hers that a crash left
        // half saved reads with the start that goes with the row.
        let same_record = view
            .start_of(&row.path)
            .ok()
            .map(|start| start.map(|start| start.as_settled(&row.content)))
            == Some(record.cloned());
        Ok(same_row && same_record)
    }

    /// Write a merge into row `i`, then move its start to the team's text, and
    /// the start of the tombstone half of its move with it. Every refusal leaves
    /// the row as it was, so it stands as a conflict until a later pass merges
    /// it:
    ///
    /// - a merge that would change the row's address while a room is open over
    ///   it, since a room is keyed by its address. Asked before the draft lock,
    ///   never under it: a room's save holds its state while it waits for that
    ///   lock. A room that opens between the question and the write meets the
    ///   change at its next save, as an external change, and keeps its text;
    /// - a row or record that changed since the decision;
    /// - a write the view refuses: text that is no page, an address held.
    ///
    /// **Three writes, in this order.** The record is marked `merging`, the row
    /// is written, and the start moves with the mark cleared. A crash after the
    /// first leaves the old row under a mark, which decides as before. A crash
    /// after the second leaves the merged row over the old start, and the mark
    /// is what keeps the next pass from reading that as her case move landed:
    /// it merges again, to the same text, and tells her if the first merge
    /// changed her words. The start never moves first, which would read the old
    /// row as in step and share it over the team's change.
    ///
    /// A merge whose text is what the row already holds writes no row: only the
    /// start moves on.
    #[allow(clippy::too_many_arguments)]
    async fn take_merge(
        &self,
        view: &DomainView<'_>,
        domain: &str,
        domain_id: DomainId,
        actor: &str,
        reading: &mut draft_conflicts::Reading<'_>,
        i: usize,
        team: &draft_conflicts::RowTeam,
        text: String,
        edited: bool,
    ) -> Result<Taken> {
        let row = reading.rows[i].clone();
        let Some(record) = reading.records[i].clone() else {
            return Ok(Taken::Left);
        };
        let leave = |why: &str| -> Result<Taken> {
            tracing::warn!(
                domain,
                actor,
                path = row.path.as_str(),
                "a merge of the team's change into this draft was left: {why}"
            );
            Ok(Taken::Left)
        };
        let merged_address = match Engine::overlay_record(&row.path, &text) {
            Ok(merged) => merged.permalink,
            Err(e) => return leave(&e.to_string()),
        };
        if merged_address != row.permalink
            && let Some(rooms) = self.collab_rooms()
            && rooms
                .has_live_room(domain, &row.permalink, Some(actor))
                .await
        {
            return leave("it would change the address of a draft open in an editor");
        }
        // Where the decision read the team's text, which is where she now
        // starts from: her own path when the team holds her share there, else
        // where she started.
        let at_path = answers_at_path(&reading.sides(i, team));
        let (from, held) = if at_path {
            (row.path.clone(), &team.at_path)
        } else {
            (
                record.from.clone().unwrap_or_else(|| row.path.clone()),
                &team.at_from,
            )
        };
        let Some(start) = held.text() else {
            return leave("the team's text there is not text");
        };
        let start = crystalline_core::to_lf(&start).into_owned();
        // A merge an earlier pass wrote and could not finish counts as this one.
        let edited = edited || record.merging == Some(true);
        let unchanged = text == row.content;
        let moved = {
            let lock = self.draft_lock(domain, actor, &row.path)?;
            let _guard = lock.lock().await;
            if !self
                .still_as_read(view, domain_id, actor, &row, Some(&record))
                .await?
            {
                return leave("it changed since this pass read it; the next pass looks again");
            }
            if !unchanged {
                let marked = crate::draft_start::DraftStart {
                    merging: Some(edited),
                    ..record.clone()
                };
                if let Err(e) = self.save_start(domain, actor, &marked) {
                    return leave(&e.to_string());
                }
                match view.write(domain_id, &row.path, &text).await {
                    Ok(None) => {}
                    Ok(Some(warning)) => {
                        tracing::warn!(domain, actor, path = row.path.as_str(), "{warning}")
                    }
                    Err(e) => {
                        if let Err(undo) = self.save_start(domain, actor, &record) {
                            tracing::warn!(
                                domain,
                                actor,
                                path = row.path.as_str(),
                                "the merge mark could not be taken off a draft whose merge was \
                                 not written; the next pass merges it again: {undo}"
                            );
                            reading.records[i] = Some(marked);
                        }
                        return leave(&e.to_string());
                    }
                }
                reading.rows[i].content = text;
                reading.records[i] = Some(marked);
            }
            let moved = crate::draft_start::DraftStart {
                from: Some(from),
                start: Some(start.clone()),
                start_sha256: None,
                merged_at: if edited {
                    Some(time::now())
                } else {
                    record.merged_at
                },
                merging: None,
                ..record
            };
            let saved = if self.take_failed_merge_start() {
                Err(EngineError::Internal(
                    "the armed failure of a test".to_string(),
                ))
            } else {
                self.save_start(domain, actor, &moved)
            };
            match saved {
                Ok(()) => {
                    reading.records[i] = Some(moved);
                    true
                }
                Err(e) => {
                    tracing::warn!(
                        domain,
                        actor,
                        path = row.path.as_str(),
                        "a draft took the team's change and its start could not move with it; \
                         the next pass merges it again: {e}"
                    );
                    false
                }
            }
        };
        if !moved {
            return Ok(if unchanged { Taken::Left } else { Taken::Wrote });
        }
        // The tombstone half of the same move starts from the same text, under
        // its own lock, taken after the draft's is let go.
        if !at_path && let Some(t) = reading.half_of(i) {
            let path = reading.rows[t].path.clone();
            let lock = self.draft_lock(domain, actor, &path)?;
            let _guard = lock.lock().await;
            match view.start_of(&path) {
                Ok(Some(half)) if Some(half.clone()) == reading.records[t] => {
                    let moved = crate::draft_start::DraftStart {
                        start: Some(start),
                        start_sha256: None,
                        ..half
                    };
                    match self.save_start(domain, actor, &moved) {
                        Ok(()) => reading.records[t] = Some(moved),
                        Err(e) => tracing::warn!(
                            domain,
                            actor,
                            path = path.as_str(),
                            "the deletion half of a merged move kept its old start: {e}"
                        ),
                    }
                }
                _ => tracing::warn!(
                    domain,
                    actor,
                    path = path.as_str(),
                    "the deletion half of a merged move changed since this pass read it"
                ),
            }
        }
        Ok(if unchanged {
            Taken::StartOnly
        } else {
            Taken::Wrote
        })
    }

    /// Save one of `actor`'s draft start records.
    fn save_start(
        &self,
        domain: &str,
        actor: &str,
        start: &crate::draft_start::DraftStart,
    ) -> Result<()> {
        let journal_dir = self.journal_state_dir()?;
        crate::draft_start::save(&journal_dir, domain, actor, start).map_err(|source| {
            EngineError::Io {
                path: format!("the draft start record of '{}'", start.path),
                source,
            }
        })
    }

    /// Write one domain's convergence record, and never fail a pull over it.
    ///
    /// The record is a report, and the rows and mirrors it describes have
    /// already moved by the time it is written: failing here would turn a
    /// record this machine could not save into a failed pull over work that
    /// landed, so it only warns.
    ///
    /// **That "the next pass corrects it" is only half true.** A stale record
    /// is a subset of the truth for an entry that is still there but should
    /// have been cleared - the next pass that touches that path settles it
    /// correctly either way. It is not a subset for an entry that is MISSING:
    /// a path that diverged this pass and never made it into the saved
    /// record because the save failed settles as `Leave` on every later pass
    /// that does not touch it again, forever. Not a regression against the
    /// in-memory record this replaced, which had the same window (a crash
    /// before it was written loses it the same way) and a wider one (it did
    /// not survive a restart at all either), so this is a known gap rather
    /// than new behaviour.
    ///
    /// **Every caller holds the domain's origin lock.** The whole struct is
    /// written at once - the conflicts and the proposal owners beside them - so
    /// two writers that both loaded before either saved would lose one of the
    /// two edits, and the lock is what makes that impossible. The writers are
    /// the two pull paths ([`Engine::origin_update_one`] and the pull a share
    /// opens with), a share recording whose the proposal is, a withdrawal
    /// forgetting it, a resolution settling one path, and
    /// [`Engine::converge_overlays`], which takes the lock itself because
    /// nothing takes it for that one.
    fn save_convergence(
        &self,
        journal_dir: &Path,
        domain: &str,
        record: &crate::overlay_journal::ConvergenceRecord,
    ) {
        if let Err(e) = crate::overlay_journal::journal_save_record(journal_dir, domain, record) {
            tracing::warn!(domain, "the convergence record could not be saved: {e}");
        }
    }

    /// Move one draft from the path the pull emptied to the path the same
    /// address now stands at. Answers whether it converged there instead.
    ///
    /// The source goes first and the destination second, which is the order
    /// [`Engine::move_within_overlay`] is forced into for the same reason: one
    /// actor holds one row per permalink per domain, so until the source is
    /// gone the destination cannot take the address. Which is why a failed
    /// destination puts the source back - through the unchecked writer, since
    /// what it restores is the state the check had already allowed and the
    /// text lives in that row and nowhere else.
    ///
    /// The destination's mirror is the one half that can fail on its own
    /// without unsaying anything: [`Engine::put_overlay_entry`] writes the row
    /// first and answers a failed mirror as a warning, which is the convention
    /// every overlay write in this file follows. So the move is row-and-mirror
    /// together in intent and the warning is logged rather than swallowed; the
    /// row is what the index serves, and the next `reindex --wipe` is what
    /// would notice the difference.
    async fn move_draft_with_the_base(
        &self,
        domain: &str,
        domain_id: DomainId,
        actor: &str,
        state_dir: &Path,
        entry: &StoredEngram,
        dest: &str,
    ) -> Result<bool> {
        let landed = crystalline_remote::state::read_base_file(state_dir, dest)?
            .is_some_and(|base| base == entry.content.as_bytes());
        let view = DomainView::for_actor(self, domain, &HashSet::new(), actor)?;
        let source_start = view.start_of(&entry.path)?;
        // The removal defers the ending of this draft's share-links and joins,
        // because a move that could not write its destination puts the source
        // back and did not happen - and a move that did not happen must not
        // have ended anybody's link on the way to not happening. Every way out
        // of here below either ends them or is that failure.
        view.drop_mid_move(domain_id, &entry.path).await?;
        if landed {
            // The rename carried this actor's own words with it: the draft is
            // the folder now, under its new name. There is no destination to
            // wait for and nothing left to share - everybody who can read the
            // domain reads that text anyway - so the links end here.
            self.end_draft_grants(domain, actor, &entry.path).await;
            return Ok(true);
        }
        let followed = source_start.clone().map(|start| {
            let from = match start.from {
                Some(from) if from == entry.path => Some(dest.to_string()),
                from => from,
            };
            crate::draft_start::DraftStart { from, ..start }
        });
        match view
            .write_moved(domain_id, dest, &entry.content, followed)
            .await
        {
            Ok(None) => {}
            // The row landed and its mirror did not. Logged rather than
            // swallowed: the index serves the row either way, and it is the
            // next `reindex --wipe` that would notice the difference.
            Ok(Some(warning)) => tracing::warn!(domain, actor, path = dest, "{warning}"),
            Err(e) => {
                if let Err(undo) = view
                    .write_unchecked(
                        domain_id,
                        &entry.path,
                        &entry.content,
                        source_start.as_ref(),
                    )
                    .await
                {
                    tracing::error!(
                        domain,
                        actor,
                        path = entry.path.as_str(),
                        "a draft could not follow the base to '{dest}' and could not be put back \
                         either: {undo}"
                    );
                }
                return Err(e);
            }
        }
        // The draft stands somewhere else now, so the links minted on the path
        // it left end with it: a grant was minted on a path, and re-sharing the
        // page under its new name is the author's to do.
        self.end_draft_grants(domain, actor, &entry.path).await;
        Ok(false)
    }

    /// What the last convergence has to say to one caller, or `None` when
    /// nothing has ever converged this domain.
    ///
    /// `cleared` is read off the record beside the journal, a fact about the
    /// last pass. The conflicts are not stored: they are read from what stands,
    /// through [`Engine::draft_conflicts`], the rule the gates read, with the
    /// file conflicts the record still keeps beside them. So a conflict survives
    /// a restart, and one a pass failed to look at is still counted.
    ///
    /// The counts are the domain's; the paths are the caller's own and nobody
    /// else's. Whoever holds the domain additionally sees how many each actor
    /// is holding open - the same split, and the same shape, the `drafts` key
    /// already reports counts in, and for the same reason: a count of
    /// somebody's unsettled work is a coordination fact, and what the draft
    /// says is theirs alone.
    ///
    /// A conflict list that cannot be read answers `None` with a warning
    /// rather than a count that would read as clean.
    async fn converged_json(
        &self,
        domain: &str,
        actor: Option<&str>,
        everyone: bool,
    ) -> Option<Value> {
        let journal_dir = self.journal_state_dir().ok()?;
        let record = crate::overlay_journal::journal_record(&journal_dir, domain);
        // Everyone holding rows or files: an actor with only files is in no
        // `overlay_counts` answer.
        let mut drafting: BTreeSet<String> = {
            let store = self.store.lock().await;
            let domain_id = store.domain_id(domain).await.ok().flatten()?;
            store
                .overlay_counts(domain_id)
                .await
                .ok()?
                .into_iter()
                .map(|(actor, _)| actor)
                .collect()
        };
        let files = self.overlay_domain_files(domain);
        if files.unreadable {
            tracing::warn!(
                domain,
                "the draft files could not be listed, so the status says nothing about the \
                 conflicts of pages or files"
            );
            return None;
        }
        drafting.extend(files.per_actor.into_keys());
        let mut per_actor: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for who in drafting {
            match self.draft_conflicts(domain, &who).await {
                Ok(conflicts) => per_actor
                    .entry(who)
                    .or_default()
                    .extend(conflicts.into_iter().map(|conflict| conflict.path)),
                Err(e) => {
                    tracing::warn!(
                        domain,
                        actor = who.as_str(),
                        "the conflicts of '{who}' could not be read, so the status says nothing \
                         about them: {e}"
                    );
                    return None;
                }
            }
        }
        per_actor.retain(|_, paths| !paths.is_empty());
        for paths in per_actor.values_mut() {
            paths.sort();
            paths.dedup();
        }
        let diverged: u64 = per_actor.values().map(|paths| paths.len() as u64).sum();
        // Absent until a convergence pass has actually run here and found
        // something to say: a pass that cleared nothing, with nothing standing,
        // reads as a domain nobody has pulled.
        if record.cleared == 0 && diverged == 0 {
            return None;
        }
        let mine: &[String] = actor
            .and_then(|who| per_actor.get(who))
            .map_or(&[], Vec::as_slice);
        let mut value = json!({
            "cleared": record.cleared,
            "diverged": diverged,
            "mine": mine,
        });
        if everyone && let Some(object) = value.as_object_mut() {
            let counts: Vec<(String, u64)> = per_actor
                .iter()
                .map(|(actor, paths)| (actor.clone(), paths.len() as u64))
                .collect();
            object.insert("actors".to_string(), json!(review::counts_json(&counts)));
        }
        Some(value)
    }

    /// End one of `actor`'s draft files when it has landed: the team holds her
    /// bytes, or holds nothing where she deleted. Answers whether it ended.
    ///
    /// Decided on what the pass read, then asked again under the file's write
    /// lock, so an upload in between is never cleared for the bytes it replaced.
    async fn settle_overlay_file(
        &self,
        journal_dir: &Path,
        root: &Path,
        domain: &str,
        actor: &str,
        file: &crate::overlay_files::FileEntry,
        state: &crystalline_remote::state::OriginState,
    ) -> Result<bool> {
        let io = |source| EngineError::Io {
            path: format!("the files overlay of '{domain}' at '{}'", file.path),
            source,
        };
        let read = |file: &crate::overlay_files::FileEntry| {
            let folds = self.file_may_fold_case(domain, root, &file.path);
            draft_conflicts::FileDraft::read(journal_dir, domain, actor, file, state, folds)
        };
        // The frozen list decides nothing about a file that has landed.
        let landed = |file: &crate::overlay_files::FileEntry| -> Result<bool> {
            let step = draft_conflicts::file_step(&read(file)?, || Ok(false))?;
            Ok(step == draft_conflicts::FileStep::Landed)
        };
        if !landed(file)? {
            // Her merged proposal moved her start: saved under the lock from a
            // fresh read, so a later pass reads it once the proposal is gone
            // from the history.
            if read(file)?.settled_shared {
                let abs = crate::overlay_files::file(journal_dir, domain, actor, &file.path)
                    .map_err(io)?;
                let lock = self.write_lock(&abs);
                let _guard = lock.lock().await;
                let draft = read(file)?;
                if draft.settled_shared
                    && let Some(record) = draft.record
                {
                    crate::draft_start::save_file(journal_dir, domain, actor, &record)
                        .map_err(io)?;
                }
            }
            return Ok(false);
        }
        self.run_file_settle_hook();
        let abs = crate::overlay_files::file(journal_dir, domain, actor, &file.path).map_err(io)?;
        let lock = self.write_lock(&abs);
        let _guard = lock.lock().await;
        let now =
            match crate::overlay_files::held(journal_dir, domain, actor, &file.path).map_err(io)? {
                crate::overlay_files::Held::Nothing => return Ok(false),
                crate::overlay_files::Held::Bytes => false,
                crate::overlay_files::Held::Tombstone => true,
            };
        let again = crate::overlay_files::FileEntry {
            tombstone: now,
            ..file.clone()
        };
        if !landed(&again)? {
            return Ok(false);
        }
        crate::overlay_files::clear(journal_dir, domain, actor, &file.path).map_err(io)?;
        Ok(true)
    }

    /// Take one path out of one actor's recorded conflicts, and answer how
    /// many they have left. A resolution settles it whichever way it went, so
    /// this runs for every arm.
    ///
    /// `cleared` beside it is deliberately left alone: it counts what the last
    /// convergence pass took out of the overlay, which a later resolution
    /// cannot change, so after a resolve the two numbers no longer sum to what
    /// that pass saw and that is the honest arithmetic rather than a drift.
    fn settle_convergence(&self, domain: &str, actor: &str, path: &str) -> u64 {
        let Ok(journal_dir) = self.journal_state_dir() else {
            return 0;
        };
        let Some(mut record) = self.convergence_to_change(&journal_dir, domain) else {
            return 0;
        };
        let left = record.settle(actor, path);
        self.save_convergence(&journal_dir, domain, &record);
        left
    }

    /// The convergence record, read strictly for a writer that saves it whole.
    /// A record that cannot be read answers `None` with a warning and is left
    /// as it is: saved back from a lenient read it would be empty, and its
    /// frozen list is what keeps an old draft's deletion in view.
    fn convergence_to_change(
        &self,
        journal_dir: &Path,
        domain: &str,
    ) -> Option<crate::overlay_journal::ConvergenceRecord> {
        match crate::overlay_journal::journal_record_strict(journal_dir, domain) {
            Ok(record) => Some(record),
            Err(e) => {
                tracing::warn!(
                    domain,
                    "the convergence record could not be read, so it is left as it is: {e}"
                );
                None
            }
        }
    }

    /// Record which overlay actor a proposal belongs to, or forget one that has
    /// been withdrawn.
    ///
    /// Best effort: what this feeds is the wording of a refusal, never a write
    /// of anybody's knowledge, and a proposal whose owner is not recorded reads
    /// as somebody else's - which is the safe way round, since it never tells
    /// one actor to withdraw a proposal that is not theirs.
    ///
    /// **Last writer wins, not first**, which matters only once more than one
    /// actor can touch one open proposal: while a reviewing domain refuses a
    /// second actor's share against an open proposal, this is never called
    /// twice for the same number by two different actors, so the map's one
    /// entry is always the opener's. If a later design serves stacked
    /// proposals and calls this for a second sharer, the insert here
    /// overwrites the recorded owner with the last sharer rather than keeping
    /// the opener - the map is also never pruned of a merged or closed
    /// proposal, only a withdrawn one. Both are tracked in `plans/backlog.md`
    /// beside the per-actor proposal chain entry, not fixed here: neither is
    /// reachable while one proposal at a time is enforced upstream of this
    /// map.
    fn record_proposal_actor(&self, domain: &str, number: u64, actor: Option<&str>) {
        let Ok(journal_dir) = self.journal_state_dir() else {
            return;
        };
        let Some(mut record) = self.convergence_to_change(&journal_dir, domain) else {
            return;
        };
        match actor {
            Some(actor) => {
                record
                    .proposals
                    .insert(number.to_string(), actor.to_string());
            }
            None => {
                record.proposals.remove(&number.to_string());
            }
        }
        self.save_convergence(&journal_dir, domain, &record);
    }

    /// The content source to read a resolved engram through: a locally
    /// registered file domain's root, or the database. Never errors, so a
    /// database-only domain (virtual, or a file domain whose rows this instance
    /// sees but whose files it does not hold) still resolves for reading.
    fn read_source(&self, name: &str) -> ContentSource {
        match self.domain_entry(name) {
            Ok(entry) => self.source_of(&entry),
            Err(_) => ContentSource::Virtual,
        }
    }

    /// The registered entry for a domain: the startup snapshot, then the
    /// discovered overlay, then a fresh re-read of the config from disk (a
    /// `domain add` only ever edits the file, never this in-memory snapshot).
    fn domain_entry(&self, name: &str) -> Result<DomainEntry> {
        self.find_domain_entry(name)
            .ok_or_else(|| self.unknown_domain_error(name, self.known_domain_names()))
    }

    /// [`Engine::domain_entry`] without the error for an unknown name.
    fn find_domain_entry(&self, name: &str) -> Option<DomainEntry> {
        if let Some(entry) = self.config.read().unwrap().domains.get(name) {
            return Some(entry.clone());
        }
        if let Some(entry) = self.discovered_domains.read().unwrap().get(name) {
            return Some(entry.clone());
        }
        self.refresh_domain(name)
    }

    /// [`Engine::domain_entry`] for a scoped read: a domain the caller may not
    /// see is answered exactly as a domain nobody registered.
    ///
    /// Both halves matter. The hidden name errors instead of resolving, and the
    /// error's `registered` list has the hidden names taken out of it - an
    /// unfiltered list would name every private domain on the instance in the
    /// error text of a request for a domain that does not exist.
    fn domain_entry_scoped(&self, name: &str, hidden: &HashSet<String>) -> Result<DomainEntry> {
        if hidden.contains(name) {
            return Err(self.unknown_domain(name, hidden));
        }
        self.find_domain_entry(name)
            .ok_or_else(|| self.unknown_domain(name, hidden))
    }

    /// The [`EngineError::UnknownDomain`] a scoped caller gets: the registered
    /// set it names, minus what the caller may not see. A hidden domain and a
    /// name nobody ever registered produce the same bytes, which is the point -
    /// existence is the secret being kept.
    fn unknown_domain(&self, name: &str, hidden: &HashSet<String>) -> EngineError {
        let registered = self
            .known_domain_names()
            .into_iter()
            .filter(|known| !hidden.contains(known))
            .collect();
        self.unknown_domain_error(name, registered)
    }

    /// The one place this engine builds an [`EngineError::UnknownDomain`].
    /// The machine owner is told which config file the name was looked up in,
    /// and why it cannot be read when it cannot; the file is read once more
    /// for that. Everybody else, and an unattended run, gets the error without
    /// it and without that read, so neither the text nor the time tells them
    /// anything ([`crate::owner_call`]). In document mode the file does not
    /// decide, so it is not named.
    fn unknown_domain_error(&self, name: &str, registered: Vec<String>) -> EngineError {
        EngineError::UnknownDomain {
            domain: name.to_string(),
            registered,
            config: self.config_note(),
        }
    }

    fn config_note(&self) -> Option<ConfigNote> {
        if !crate::owner_call::may_name_files() || self.config_in_document() {
            return None;
        }
        let path = self.config_file_path()?;
        Some(match self.config_reader.read(&path) {
            Ok(ConfigFile::Read(_)) => ConfigNote::Read(path),
            Ok(ConfigFile::Missing) => ConfigNote::Missing(path),
            Err(error) => ConfigNote::Unreadable(error),
        })
    }

    /// Re-read the global config from disk looking for a domain registered
    /// after this engine started. A hit is served from now on and, for a file
    /// domain on the daemon, watched ([`Engine::take_in`]). `None` when the
    /// file could not be read, too: the name is not found, the log has the
    /// reason, and [`Engine::unknown_domain_error`] tells the machine owner.
    fn refresh_domain(&self, name: &str) -> Option<DomainEntry> {
        let fresh = self.reread_config().ok()?;
        let entry = fresh.domains.get(name)?.clone();
        self.take_in(name, &entry, true);
        Some(entry)
    }

    /// The effective config as the file has it right now: the same file this
    /// engine persists to (its `--config` override, else the default global
    /// path) with the environment overlay layered back on, so a post-startup
    /// re-read sees what a fresh load would, environment overrides included.
    /// No file is the overlay over the default configuration.
    ///
    /// An error says that the file is there and cannot be read, and why; it is
    /// in the log already ([`ConfigReader`]). When the path cannot be resolved
    /// at all (no home folder) there is no file to speak of, so the answer is
    /// the configuration in memory: no further registrations and no error.
    ///
    /// Shared by [`Engine::refresh_domain`], which caches what it finds and
    /// arms a watch for it, and [`Engine::diagnostic_file_domains`], which
    /// deliberately does neither. Keep the two together: they read the same
    /// file the same way and only differ in what they do with the answer.
    fn reread_config(&self) -> std::result::Result<GlobalConfig, ConfigReadError> {
        if self.config_in_document() {
            // The document lives in memory; nothing else writes it.
            return Ok(self.config());
        }
        match self.config_file_path() {
            Some(path) => reread_config_at(&self.config_reader, &path, &self.overlay),
            None => Ok(self.config()),
        }
    }

    /// The `--config` override this engine started with, `None` for the
    /// default resolution (`CRYSTALLINE_CONFIG`, else the global path): what
    /// a registration this engine runs for a client hands
    /// [`crate::overlay::load`], so it writes the file this engine reads.
    pub fn config_override(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }

    /// This machine's `<state>/kept` folder as this engine knows it, `None`
    /// without a state folder, as the co-editing rooms see it.
    pub fn kept_folder(&self) -> Option<PathBuf> {
        self.kept_dir()
    }

    /// This machine's state folder as this engine knows it, `None` without
    /// one: where a registration this engine runs for a client records the
    /// one-time domains root check.
    pub fn state_folder(&self) -> Option<PathBuf> {
        self.journal_state_dir().ok()
    }

    /// The configuration a routing block is built from, as this engine sees
    /// it now: the file re-read with the environment overlay, every
    /// registered domain (a domain registered after start included), and
    /// the names of the domains an environment variable defines. The
    /// database block is left out: a routing block never needs it, and a
    /// Postgres url can carry a password. For `crystalline prompt system`,
    /// whose own read of the config file misses what a database holds and,
    /// inside an app package, can open the package's private copy.
    pub fn routing_config(&self) -> (GlobalConfig, Vec<String>) {
        let mut cfg = self.reread_config().unwrap_or_else(|_| self.config());
        cfg.domains = self.registered_domain_entries();
        cfg.database = None;
        let env = self
            .overlay
            .env_domains()
            .map(|(name, _)| name.clone())
            .collect();
        (cfg, env)
    }

    /// Pick up a domain a registration just wrote to the config file, the
    /// way a sync of a domain this engine has not seen yet does: cached and,
    /// for a file domain on the daemon, watched. `false` when the file does
    /// not hold the name.
    pub fn discover_registered_domain(&self, name: &str) -> bool {
        self.refresh_domain(name).is_some()
    }

    /// The configuration file this engine reads and persists to: its
    /// `--config` override, else the default global path. `None` when the
    /// default path cannot be resolved at all (no home directory to put it
    /// in), which is the one case where there is no file to speak of.
    ///
    /// Says nothing about whether the file exists or parses; a caller that
    /// needs to know reads it.
    pub fn config_file_path(&self) -> Option<PathBuf> {
        match &self.config_path {
            Some(p) => Some(p.clone()),
            None => crystalline_core::config::global_config_path().ok(),
        }
    }
}

/// The title an engram's text declares, if it parses.
fn engram_title(text: &str) -> Option<String> {
    parse_engram(text)
        .ok()
        .map(|engram| engram.frontmatter.title)
}

/// An engram's `(permalink, title)` as its text declares them, the permalink
/// falling back to `fallback_permalink` when the frontmatter names none.
fn engram_names(text: &str, fallback_permalink: &str) -> (String, String) {
    match parse_engram(text) {
        Ok(engram) => (
            engram
                .frontmatter
                .permalink
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| fallback_permalink.to_string()),
            engram.frontmatter.title,
        ),
        Err(_) => (fallback_permalink.to_string(), String::new()),
    }
}

/// What a batch owes the change bus for rows it has already committed, said
/// when the guard drops: on the normal exit and on every early `?` alike, so a
/// batch that fails halfway still tells open pages about what landed. A row is
/// pushed only after its own store commit, which keeps the announce-after-
/// commit rule, and [`Engine::announce`] never awaits, so dropping is safe
/// anywhere. Never create one while holding the store guard across a push.
pub(crate) struct PendingAnnouncements<'a> {
    engine: &'a Engine,
    paths: BTreeMap<String, Vec<PathChange>>,
    drops: BTreeMap<String, Vec<EngramChanged>>,
}

impl<'a> PendingAnnouncements<'a> {
    pub(crate) fn new(engine: &'a Engine) -> Self {
        PendingAnnouncements {
            engine,
            paths: BTreeMap::new(),
            drops: BTreeMap::new(),
        }
    }

    /// A committed change to one path in `domain`, for [`Engine::announce_paths`].
    pub(crate) fn push_path(&mut self, domain: &str, change: PathChange) {
        self.paths
            .entry(domain.to_string())
            .or_default()
            .push(change);
    }

    /// A committed draft drop in `domain`, for [`Engine::announce_draft_drops`].
    pub(crate) fn push_drop(&mut self, domain: &str, change: EngramChanged) {
        self.drops
            .entry(domain.to_string())
            .or_default()
            .push(change);
    }

    /// Move what `view` has collected so far into the guard and keep it
    /// collecting, so a drop that lands before a later `?` is still owed.
    pub(crate) fn push_drops_from(&mut self, domain: &str, view: &DomainView) {
        for change in view.take_drops() {
            self.push_drop(domain, change);
        }
        view.collect_drops();
    }
}

impl Drop for PendingAnnouncements<'_> {
    fn drop(&mut self) {
        for (domain, changes) in std::mem::take(&mut self.paths) {
            self.engine.announce_paths(&domain, changes, None);
        }
        for (domain, batch) in std::mem::take(&mut self.drops) {
            self.engine.announce_draft_drops(&domain, batch);
        }
    }
}

/// [`Engine::reread_config`] over its inputs, so the read can run where the
/// engine cannot be borrowed (the blocking pool).
fn reread_config_at(
    reader: &ConfigReader,
    path: &Path,
    overlay: &EnvOverlay,
) -> std::result::Result<GlobalConfig, ConfigReadError> {
    Ok(overlay.apply(&reader.read(path)?.into_config()))
}

/// [`Engine::registered_domain_entries`] over its three tiers: the startup
/// snapshot, then the discovered overlay, then what the file says now, each
/// adding only the names the tiers before it lack.
fn union_registrations(
    mut entries: IndexMap<String, DomainEntry>,
    discovered: &HashMap<String, DomainEntry>,
    fresh: Option<GlobalConfig>,
) -> IndexMap<String, DomainEntry> {
    for (name, entry) in discovered {
        entries.entry(name.clone()).or_insert_with(|| entry.clone());
    }
    if let Some(fresh) = fresh {
        for (name, entry) in fresh.domains {
            entries.entry(name).or_insert(entry);
        }
    }
    entries
}

impl Engine {
    /// The file domains a diagnostic read covers, as `(name, root)` pairs:
    /// everything [`Engine::sync_targets`] would sync, plus every file domain
    /// the config file names right now, so a domain registered after this
    /// daemon started is diagnosed rather than reported as entirely
    /// unindexed. `only` narrows the set to one domain; naming a virtual
    /// domain is an empty answer (a virtual domain has no files to stamp),
    /// and naming a domain nobody registered is an error.
    ///
    /// Deliberately not routed through [`Engine::domain_entry`]: that path
    /// ends in [`Engine::refresh_domain`], which caches the hit and arms a
    /// watch, so merely diagnosing a domain would start indexing it and the
    /// "not indexed yet" a report just printed would quietly fix itself
    /// behind the reader's back. A diagnosis only reads.
    fn diagnostic_file_domains(&self, only: Option<&str>) -> Result<Vec<(String, PathBuf)>> {
        let mut targets = self.sync_targets(None)?;
        // A file that cannot be read adds nothing: the diagnosis covers what
        // this engine knows.
        let fresh = self.reread_config().ok();
        if let Some(fresh) = &fresh {
            for (name, entry) in &fresh.domains {
                if targets.iter().any(|(n, _)| n == name) {
                    continue;
                }
                if let Some(root) = entry.file_path().filter(|_| !entry.is_virtual()) {
                    targets.push((name.clone(), root));
                }
            }
        }
        if let Some(name) = only {
            let registered = self.known_domain_names().iter().any(|n| n == name)
                || fresh.is_some_and(|c| c.domains.contains_key(name));
            if !registered {
                return Err(self.unknown_domain_error(name, self.known_domain_names()));
            }
            targets.retain(|(n, _)| n == name);
        }
        Ok(targets)
    }

    /// Every domain name this instance has a registration for, resolved the way
    /// a *named* lookup resolves one: the startup snapshot, the discovered
    /// overlay, then a re-read of the configuration file on disk - the three
    /// tiers of `Engine::domain_entry`, so what one verb calls registered
    /// another cannot call an orphan.
    ///
    /// A union of the three and not a replacement by the newest: the file is
    /// not a superset of the snapshot (an engine can be built over a
    /// configuration that was never written to that file, which is what a
    /// one-shot command and every test engine are), and `domain_entry` is an OR
    /// across the tiers, so this is too.
    ///
    /// One file read per call, never one per name, and never a write: unlike
    /// `Engine::refresh_domain` nothing found here is cached into the
    /// discovered overlay and no watch is armed for it, because merely asking
    /// whether a domain is registered must not start indexing it. The file read
    /// failing is read as no further registrations, so the answer narrows and
    /// never widens on an unreadable configuration.
    ///
    /// **This is the set collection may key on.** A caller deciding that rows
    /// are collectable, or stamping `last_registered` for one that is not, must
    /// resolve "registered" through here rather than through
    /// `Engine::known_domain_names`, whose two tiers miss a registration this
    /// process has never been asked about by name.
    pub fn registered_domain_names(&self) -> HashSet<String> {
        self.registered_domain_entries().into_keys().collect()
    }

    /// [`Engine::registered_domain_names`] with each name's entry: the same
    /// three-tier union, resolved in the order [`Engine::domain_entry`]
    /// resolves a name (snapshot, then discovered overlay, then the file), so
    /// a name every tier holds is served with the entry a named read would
    /// get. The same one file read, and the same absence of side effects:
    /// nothing found here is cached or watched.
    ///
    /// **This is what a listing iterates.** The CLI's `domain add` registers a
    /// domain by editing the config file from another process, and a daemon
    /// that runs takes it in at its next look ([`Engine::look_at_config`]),
    /// never into its snapshot. A listing drawn from the snapshot alone
    /// therefore omitted a domain every named verb resolved and every search
    /// hit, until the daemon restarted - which is what Fluid's home screen and
    /// the `list_domains` tool showed a user who had just added one.
    fn registered_domain_entries(&self) -> IndexMap<String, DomainEntry> {
        let snapshot = self.config.read().unwrap().domains.clone();
        let discovered = self.discovered_domains.read().unwrap().clone();
        union_registrations(snapshot, &discovered, self.reread_config().ok())
    }

    /// [`Engine::registered_domain_names`] for the one caller that may not
    /// accept a narrowed answer: `None` when the configuration file could not
    /// be read, `Some` of the same three-tier union when it could.
    ///
    /// The difference is the whole point. Serving narrows on an unreadable
    /// file and is right to: the worst it costs is a domain that is not
    /// answered for until the file is readable again. A caller that DELETES on
    /// absence cannot narrow, because a file it could not read is not evidence
    /// that anything is absent from it - and a file that is not there at all
    /// is indistinguishable from one in which every domain was just removed.
    /// So a missing file is `None` here as surely as an unparseable one, even
    /// though every other reader ([`overlay::load_file`] at the start,
    /// [`ConfigReader`] after it) takes a missing file for an empty
    /// configuration (which is right for them: an installation configured
    /// entirely by environment variables has no file and is not
    /// misconfigured).
    ///
    /// Still the union of all three tiers, never the file alone: the file is
    /// not a superset of the startup snapshot, and a domain registered in the
    /// snapshot is registered.
    fn registered_domain_names_checked(&self) -> Option<HashSet<String>> {
        if self.config_in_document() {
            let mut names: HashSet<String> = self.known_domain_names().into_iter().collect();
            names.extend(self.config().domains.into_keys());
            return Some(names);
        }
        let path = self.config_file_path()?;
        if !path.is_file() {
            return None;
        }
        let file = overlay::load_file(&path).ok()?;
        let fresh = self.overlay.apply(&file);
        let mut names: HashSet<String> = self.known_domain_names().into_iter().collect();
        names.extend(fresh.domains.keys().cloned());
        Some(names)
    }

    /// Every domain name this engine has been *told* about: the startup
    /// snapshot plus anything a named lookup has discovered since.
    ///
    /// Two of the three tiers [`Engine::domain_entry`] resolves through, so it
    /// is not the registered set and must not be used as one: a domain the
    /// configuration file gained since startup, and that nothing has named
    /// here yet, is registered and absent from this. It names what this
    /// instance is currently syncing and what an error message may list, both
    /// of which want the cheap in-memory answer. Use
    /// [`Engine::registered_domain_names`] to decide whether a domain is
    /// registered at all.
    fn known_domain_names(&self) -> Vec<String> {
        self.known_domain_names_where(|_| true)
    }

    /// The names of [`Engine::known_domain_names`] that `keep` accepts, each
    /// once: a settings change can bring a discovered domain into the snapshot
    /// as well. The one place that reads the two tiers, so
    /// [`Engine::knows_domain`] can never disagree with it.
    fn known_domain_names_where(&self, keep: impl Fn(&str) -> bool) -> Vec<String> {
        let config = self.config.read().unwrap();
        let discovered = self.discovered_domains.read().unwrap();
        config
            .domains
            .keys()
            .chain(
                discovered
                    .keys()
                    .filter(|name| !config.domains.contains_key(*name)),
            )
            .filter(|name| keep(name))
            .cloned()
            .collect()
    }

    /// Forget a domain removed by `domain remove` while this engine is live:
    /// drop it from the discovered overlay and, on the daemon, tell the
    /// watcher to stop watching its root.
    ///
    /// The index rows are not touched here because they are not this
    /// function's business: `domain_remove` clears them in the same removal,
    /// and any that outlive it (a removal on another instance, an upgrade that
    /// inherited them) are the orphan collector's, which ages them out on the
    /// daemon's sweep. A reindex is never the remedy for a row.
    pub fn forget_domain(&self, name: &str) {
        self.forget_contradiction_domain(name);
        // Its background failures go with it, with no recovery line.
        crystalline_index::forget_unreadable(&self.unreadable_engrams, name);
        self.origin_poll_failures.forget(name);
        self.backup_failures.forget(name);
        self.host_renew_failures.forget(name);
        self.coedit_save_failures.forget(name);
        self.team_record_failures.forget(name);
        self.origin_state_failures.forget(name);
        self.last_synced.lock().unwrap().remove(name);
        self.reparse_waits.lock().unwrap().remove(name);
        self.index_memos.lock().unwrap().remove(name);
        self.digest_memories.lock().unwrap().remove(name);
        self.bump_reflection_generation(name);
        self.discovered_domains.write().unwrap().remove(name);
        // Once no registration is left, so that a walk that ends now notes
        // nothing after it (`note_walk_count`).
        self.walk_counts.lock().unwrap().remove(name);
        self.mark_names_stale();
        if let Some(tx) = &self.watch_tx {
            let _ = tx.send(WatchEvent::Remove(name.to_string()));
        }
        // Last: a look that hears of it finds everything above done.
        self.note_freed_name(name);
    }

    /// Resolve an identifier to a descriptor and the content source to read
    /// it through. The grammar is deliberately two-form: a bare permalink or
    /// title is domain-relative (within the passed `domain`, or across all
    /// domains when none is passed) and a `crystalline://` URL is the one
    /// absolute, cross-domain form - mirroring the `[[target]]` /
    /// `[[domain:target]]` wikilink pair. A scheme-less `domain/permalink`
    /// composite is not part of the grammar, since domain names are per-user
    /// configuration and must never ride inside an identifier. Neither is a
    /// file path: a domain-scoped miss names the permalink the identifier's
    /// slug is instead ([`lookup_in_domain`]). Resolution goes through the
    /// store, so a virtual domain (or any database-only domain) resolves
    /// without a filesystem root.
    async fn resolve(
        &self,
        identifier: &str,
        domain: Option<&str>,
    ) -> Result<(EngramDescriptor, ContentSource)> {
        self.resolve_scoped(identifier, domain, &HashSet::new(), false)
            .await
    }

    /// [`Engine::resolve`] for a call that has already named the domain it acts
    /// on: an identifier may not move the call to a different one.
    ///
    /// Every write verb takes a `domain` beside its identifier, and every
    /// surface gates on THAT name - the REST layer resolves the caller's rights
    /// for it before the verb runs, and an MCP tool call is gated the same way.
    /// The absolute `crystalline://` form, though, overrides the domain hint
    /// wherever it is accepted ([`Engine::resolve_scoped`]'s first branch), so
    /// a write that resolved it would act on a domain nobody gated: a move out
    /// of a private domain into a readable one, a superseded pair written into
    /// a private engram's file, an `evolve_ack` stamped into one. The reads
    /// are safe because they resolve through the scoped resolver and a hidden
    /// domain is simply absent from it; the writes carry the acting scope but
    /// resolve nothing with it, and this is the boundary that makes that
    /// unnecessary.
    ///
    /// So the rule is the narrow one that costs nothing legitimate: on a call
    /// that names a domain, an absolute identifier naming a DIFFERENT one is
    /// refused. The same-domain absolute form still resolves, and a bare
    /// permalink or title is domain-relative as it always was. The refusal is
    /// the [`EngineError::NotFound`] a missing engram produces, built from the
    /// caller's own words, so it discloses nothing about whether that domain
    /// exists at all - a hidden domain, an unregistered one and a permalink
    /// nobody wrote are one answer.
    ///
    /// The comparison is exact. Domain names are matched exactly everywhere
    /// else in this engine (the registry is a map keyed by the name as
    /// written), so folding case here would be this one place disagreeing with
    /// the lookup it stands in front of.
    ///
    /// **The completeness claim this buys**, which the surfaces above rely on:
    /// a write verb resolves only inside the domain its parameters name, so
    /// gating those names - `domain`, plus `destination_domain` on a move,
    /// which are the only domain-valued fields any write parameter carries -
    /// gates the whole call.
    pub(crate) async fn resolve_in(
        &self,
        identifier: &str,
        domain: &str,
    ) -> Result<(EngramDescriptor, ContentSource)> {
        if let Some(url) = CrystallineUrl::parse(identifier)
            && url.domain != domain
        {
            return Err(EngineError::NotFound(format!(
                "no engram '{}' in domain '{}'",
                url.permalink, url.domain
            )));
        }
        self.resolve(identifier, Some(domain)).await
    }

    /// [`Engine::resolve_scoped`] with this reader's own drafts shadowing the
    /// base rows, and the text they should be read through.
    ///
    /// **The registered-set screen composes ahead of the actor dimension, and
    /// this is where that order is kept.** `hidden` has already been resolved
    /// by the caller through [`Engine::hidden_for`] and it is applied first, by
    /// the very same [`Engine::resolve_scoped`] a direct read uses: a draft in
    /// a domain this reader may not see, and a draft in a domain this instance
    /// has no registration for, are both absent before whose-draft-is-it is
    /// ever asked. Asking in the other order would make a draft the one thing
    /// that could name a private domain.
    ///
    /// A bare identifier with no domain named FINDS base rows only: the
    /// cross-domain form counts its matches to decide whether an identifier is
    /// ambiguous, and drafts would make that count depend on who is asking, so
    /// naming the domain is how a reader reaches a draft at a path the files
    /// never held. It still honours a tombstone, and that costs nothing: by the
    /// time one base row has been resolved the domain is known, so "has this
    /// reader deleted it" is one lookup away and a deletion is a deletion
    /// however the engram was addressed.
    async fn resolve_shadowed(
        &self,
        identifier: &str,
        domain: Option<&str>,
        hidden: &HashSet<String>,
        scope: &crate::scope::Scope,
    ) -> Result<(EngramDescriptor, ContentSource, Option<String>)> {
        let named = match CrystallineUrl::parse(identifier) {
            Some(url) => Some(url.domain),
            None => domain.map(str::to_string),
        };
        // A name nobody registered builds no view and is left to
        // `resolve_scoped` to answer, exactly as it was before the view
        // existed: the miss it produces is the one an engram that was never
        // written produces, and an early refusal here would not be.
        let view = named
            .as_deref()
            .filter(|name| !hidden.contains(*name))
            .and_then(|name| DomainView::for_read(self, name, hidden, scope).ok());
        let Some(actor) = view.as_ref().and_then(|view| view.actor()) else {
            let (desc, source) = self
                .resolve_scoped(identifier, domain, hidden, true)
                .await?;
            // A bare identifier with no domain named reaches here, and by now
            // the domain IS known: the descriptor says which one. So a path
            // this reader has tombstoned is absent for them however they
            // addressed it. Only the DRAFT half stays conditional on naming a
            // domain - see the doc above.
            let view = DomainView::for_read(self, &desc.domain, hidden, scope)?;
            let Some(actor) = view.actor().map(str::to_string) else {
                return Ok((desc, source, None));
            };
            // The rule is `DomainView::shadow`'s, the same function the write
            // path resolves through: a tombstone says this PATH holds nothing
            // for them, and the address may well have moved to another path of
            // their own. The miss it would raise does not name a domain,
            // because this identifier did not.
            let (desc, source) = view
                .shadow(identifier, Ok((desc, source)), || {
                    format!("no engram matches '{}'", shown(identifier))
                })
                .await?;
            return Ok((desc, source, Some(actor)));
        };
        let view = view
            .as_ref()
            .expect("an overlay actor is only resolved for a named domain");
        let name = view.domain().to_string();
        // **A tombstone is about a PATH, and an address can move off it**, and
        // that rule lives in `DomainView::shadow` rather than here: the write
        // path resolves through the very same function, so what this reader can
        // open at an address is what they can save at it.
        let base = self.resolve_scoped(identifier, domain, hidden, true).await;
        let (desc, source) = view
            .shadow(identifier, base, || {
                format!("no engram '{}' in domain '{name}'", shown(identifier))
            })
            .await?;
        Ok((desc, source, Some(actor.to_string())))
    }

    /// [`Engine::resolve`] with the domains the caller may not see subtracted.
    ///
    /// A hidden domain resolves as an empty one rather than as a refusal: the
    /// lookup is skipped and the miss falls through to the very same
    /// [`EngineError::NotFound`] an engram that was never written produces,
    /// byte for byte, because it is produced by the same function,
    /// [`domain_miss`], with no suggestion: [`lookup_in_domain`] never runs
    /// for a hidden domain, so no hint can name what is in there. That
    /// equality is the property this whole path exists for - a caller must
    /// not be able to tell "you may not see this" from "there is nothing
    /// here" - and it holds by construction rather than by two messages being
    /// kept in step.
    ///
    /// The bare cross-domain form filters its matches before it counts them, so
    /// a hidden domain neither makes an identifier ambiguous nor gets its name
    /// printed into the ambiguity error.
    ///
    /// `on_reader` is set by the read verbs, whose lookup decides no write:
    /// they ask the engine's reader. Every other caller resolves a target it
    /// is about to write and asks the writer, as before.
    async fn resolve_scoped(
        &self,
        identifier: &str,
        domain: Option<&str>,
        hidden: &HashSet<String>,
        on_reader: bool,
    ) -> Result<(EngramDescriptor, ContentSource)> {
        let writer = if on_reader {
            None
        } else {
            Some(self.store.lock().await)
        };
        let store: &dyn ReadStore = match &writer {
            Some(writer) => &**writer,
            None => self.reader(),
        };
        if let Some(url) = CrystallineUrl::parse(identifier) {
            let found = if hidden.contains(&url.domain) {
                None
            } else {
                store.find_engram(&url.domain, &url.permalink).await?
            };
            let d = found.ok_or_else(|| {
                EngineError::NotFound(format!(
                    "no engram '{}' in domain '{}'",
                    url.permalink, url.domain
                ))
            })?;
            let source = self.read_source(&url.domain);
            return Ok((d, source));
        }

        if let Some(dom) = domain {
            let found = if hidden.contains(dom) {
                DomainLookup::Missing { suggest: None }
            } else {
                lookup_in_domain(store, dom, identifier).await?
            };
            let d = match found {
                DomainLookup::Found(d) => d,
                DomainLookup::Missing { suggest } => {
                    return Err(EngineError::NotFound(domain_miss(
                        identifier,
                        dom,
                        suggest.as_deref(),
                    )));
                }
            };
            let source = self.read_source(dom);
            return Ok((d, source));
        }

        // Bare identifier across all domains, minus the ones this caller may
        // not see. Filtered before the count, so a hidden twin neither turns a
        // single match into an ambiguity nor names itself in the error.
        let mut matches = store.find_engram_any(identifier).await?;
        drop(writer);
        matches.retain(|d| !hidden.contains(&d.domain));
        match matches.len() {
            0 => Err(EngineError::NotFound(format!(
                "no engram matches '{identifier}'"
            ))),
            1 => {
                let d = matches.remove(0);
                let source = self.read_source(&d.domain);
                Ok((d, source))
            }
            _ => {
                let doms: Vec<String> = matches.iter().map(|d| d.domain.clone()).collect();
                Err(EngineError::Ambiguous(format!(
                    "'{identifier}' matches engrams in multiple domains: [{}]; pass a domain",
                    doms.join(", ")
                )))
            }
        }
    }

    /// Parse and index one markdown document into a domain, whatever its origin.
    /// This is the content-agnostic tail shared by every mutation: file writes
    /// pass the on-disk stamp and `None`; virtual writes pass a synthesized stamp
    /// and, for an edit, the CAS `expected_sha`. Everything after `parse_engram`
    /// (upsert, chunk, resolve refs) is identical, and it all runs in one
    /// transaction.
    ///
    /// `store_full` controls what lands in the `content` column. A file domain
    /// stores the body only (its source of truth is the file on disk, read back
    /// verbatim), matching the historical projection. A virtual domain has no
    /// file, so it stores the full markdown (frontmatter plus body): that is the
    /// exact document a read, edit, export or CAS checksum must round-trip, and
    /// `virtual_stamp` hashed the same full markdown.
    #[allow(clippy::too_many_arguments)]
    async fn index_markdown(
        &self,
        store: &dyn Store,
        domain_id: DomainId,
        rel: &str,
        text: &str,
        stamp: FileStamp,
        expected_sha: Option<&str>,
        store_full: bool,
    ) -> Result<EngramId> {
        self.index_markdown_in(
            store,
            domain_id,
            rel,
            text,
            stamp,
            expected_sha,
            store_full,
            None,
        )
        .await
    }

    /// [`Engine::index_markdown`], behind the host-lock fence of the file
    /// domain whose folder is `fenced` ([`Engine::file_row_fence`]): the
    /// rows commit only while this instance still holds its lock.
    #[allow(clippy::too_many_arguments)]
    async fn index_markdown_in(
        &self,
        store: &dyn Store,
        domain_id: DomainId,
        rel: &str,
        text: &str,
        stamp: FileStamp,
        expected_sha: Option<&str>,
        store_full: bool,
        fenced: Option<&Path>,
    ) -> Result<EngramId> {
        // The index holds LF only, whatever line endings the text came with: a
        // file domain's CRLF file is indexed as LF (its stamp stays the one of
        // the bytes on disk, which a read never rewrites), and a virtual row
        // stores the LF text with a stamp that describes it.
        let text = crystalline_core::to_lf(text);
        let mut stamp = stamp;
        if store_full && let std::borrow::Cow::Owned(lf) = &text {
            stamp.size = lf.len() as u64;
            stamp.sha256 = sha256_hex(lf.as_bytes());
        }
        let text = text.as_ref();
        let engram = parse_engram(text).map_err(|e| EngineError::Invalid(e.to_string()))?;
        let mut record = EngramRecord::from_engram(&engram, rel, stamp);
        if store_full {
            record.content = text.to_string();
        }

        let tx = store.begin().await?;
        let result = async {
            if let Some(root) = fenced {
                self.file_row_fence(store, domain_id, root).await?;
            }
            let id = store
                .upsert_engram_checked(domain_id, &record, expected_sha)
                .await?;
            let chunks = chunk_engram(
                &record.title,
                record.description.as_deref(),
                &record.content,
                &self.chunk_params,
            );
            store.replace_chunks(id, &chunks).await?;
            store.resolve_pending_relations(domain_id).await?;
            store.resolve_pending_links(domain_id).await?;
            // A MANIFEST carries the domain's `## Tag Aliases` declarations, so a
            // single-engram write, edit, scaffold or file reindex of it refreshes
            // the derived alias rows in the same transaction - the table never
            // needs a full sync to catch up.
            if rel == "MANIFEST.md" {
                store
                    .replace_tag_aliases(domain_id, &crystalline_core::tag_alias_pairs(text))
                    .await?;
            }
            Ok::<EngramId, EngineError>(id)
        }
        .await;
        match result {
            Ok(id) => {
                tx.commit().await?;
                Ok(id)
            }
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
        }
    }

    /// Upsert a single file into the store from disk, carrying the on-disk stamp
    /// so the watcher does not reprocess it. The file-origin wrapper over
    /// [`Engine::index_markdown`].
    async fn reindex_file(
        &self,
        store: &dyn Store,
        domain_id: DomainId,
        root: &Path,
        rel: &str,
    ) -> Result<EngramId> {
        let abs = join_rel(root, rel);
        let (bytes, stamp) = read_stamped(&abs)?;
        let text =
            String::from_utf8(bytes).map_err(|_| EngineError::Invalid(not_utf8_message(&abs)))?;
        // A file domain stores the body only; its source of truth is the file.
        // Its rows are written only by the domain's host.
        self.index_markdown_in(store, domain_id, rel, &text, stamp, None, false, Some(root))
            .await
    }

    /// Load an engram's parsed form through a content source: the file on disk
    /// for a file domain, or the stored `content` column for a virtual domain.
    /// Backs validation and schema inference across both kinds.
    pub(crate) async fn load_engram(
        &self,
        source: &ContentSource,
        domain_id: DomainId,
        rel: &str,
    ) -> Option<Engram> {
        match source {
            ContentSource::File { root } => read_engram_file(root, rel),
            ContentSource::Virtual => {
                let content = self
                    .reader()
                    .engram_content(domain_id, rel)
                    .await
                    .ok()
                    .flatten()?;
                parse_engram(&content).ok()
            }
        }
    }

    /// Load an engram's full markdown through the read-path policy: the local
    /// file when a file domain holds it on disk, else the stored `content`
    /// column. This keeps files-are-truth for the host while serving virtual and
    /// non-host reads from the database.
    pub(crate) async fn load_content(
        &self,
        source: &ContentSource,
        desc: &EngramDescriptor,
    ) -> Result<String> {
        self.load_content_from(source, desc, false).await
    }

    /// [`Engine::load_content`] for a read verb, whose answer decides no
    /// write: a row is read through the engine's reader.
    pub(crate) async fn load_content_to_read(
        &self,
        source: &ContentSource,
        desc: &EngramDescriptor,
    ) -> Result<String> {
        self.load_content_from(source, desc, true).await
    }

    async fn load_content_from(
        &self,
        source: &ContentSource,
        desc: &EngramDescriptor,
        on_reader: bool,
    ) -> Result<String> {
        if let ContentSource::File { root } = source {
            let abs = join_rel(root, &desc.path);
            match std::fs::read_to_string(&abs) {
                Ok(text) => return Ok(text),
                // A file that is there but not UTF-8 is refused, never
                // answered from the row: a file domain's row holds the body
                // only, so the answer would lose the frontmatter, and an edit
                // built on it would write the document without it.
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                    return Err(text_read_error(&abs, e));
                }
                Err(_) => {}
            }
        }
        let content = if on_reader {
            self.reader()
                .engram_content(desc.domain_id, &desc.path)
                .await?
        } else {
            let store = self.store.lock().await;
            store.engram_content(desc.domain_id, &desc.path).await?
        };
        content.ok_or_else(|| {
            EngineError::NotFound(format!(
                "no content stored for '{}' in domain '{}'",
                desc.permalink, desc.domain
            ))
        })
    }
}

/// The not-found text for a domain-scoped identifier. The prefix is the one a
/// never-written engram has always produced and stays byte for byte; the
/// glued-domain hint wins, then the permalink the identifier probably meant.
pub(crate) fn domain_miss(identifier: &str, dom: &str, suggest: Option<&str>) -> String {
    // The one wrong shape agents keep producing is the domain glued onto the
    // permalink; the error teaches the fix so a stumble recovers in one step.
    if let Some(rest) = identifier
        .strip_prefix(dom)
        .and_then(|r| r.strip_prefix('/'))
        .filter(|r| !r.is_empty())
    {
        return format!(
            "no engram '{identifier}' in domain '{dom}'. An identifier without crystalline:// is domain-relative - retry with '{rest}'"
        );
    }
    match suggest {
        Some(permalink) => {
            format!("no engram '{identifier}' in domain '{dom}'. Did you mean `{permalink}`?")
        }
        None => format!("no engram '{identifier}' in domain '{dom}'"),
    }
}

#[cfg(test)]
mod domain_lookup_tests {
    use super::*;

    #[test]
    fn a_domain_miss_keeps_its_prefix_and_lets_the_glued_hint_win() {
        assert_eq!(
            domain_miss("nope", "eng", None),
            "no engram 'nope' in domain 'eng'"
        );
        assert_eq!(
            domain_miss(
                "guides/Agent Workflow Guide",
                "eng",
                Some("guides/agent-workflow-guide")
            ),
            "no engram 'guides/Agent Workflow Guide' in domain 'eng'. Did you mean `guides/agent-workflow-guide`?"
        );
        // The glued-domain hint wins over a suggestion.
        assert_eq!(
            domain_miss("eng/Guide", "eng", Some("eng/guide")),
            "no engram 'eng/Guide' in domain 'eng'. An identifier without crystalline:// is domain-relative - retry with 'Guide'"
        );
    }

    fn unknown(config: Option<ConfigNote>) -> EngineError {
        EngineError::UnknownDomain {
            domain: "x".into(),
            registered: vec!["eng".into(), "ideas".into()],
            config,
        }
    }

    #[test]
    fn an_unknown_domain_says_what_the_config_file_says_to_it() {
        let path = PathBuf::from("/srv/config.yaml");
        let plain = "domain 'x' not registered; registered: [eng, ideas]";
        let unreadable = ConfigNote::Unreadable(ConfigReadError {
            path: path.clone(),
            reason: "it is not a file".into(),
        });
        for (config, text) in [
            (None, plain.to_string()),
            (
                Some(ConfigNote::Read(path.clone())),
                format!("{plain}; config file: /srv/config.yaml"),
            ),
            (
                Some(ConfigNote::Missing(path)),
                format!("{plain}; config file: /srv/config.yaml (does not exist)"),
            ),
            (
                Some(unreadable),
                "domain 'x' cannot be looked up: the config file /srv/config.yaml cannot be \
                 read: it is not a file; known domains: [eng, ideas]"
                    .to_string(),
            ),
        ] {
            let error = unknown(config);
            assert_eq!(error.to_string(), text);
            assert_eq!(error.text_to_keep(), plain, "nothing of it is kept");
        }
    }

    /// Every lookup of the engine names the file to the owner, and to nobody
    /// else. Without a file it says that there is none.
    #[tokio::test]
    async fn a_lookup_names_the_config_file_to_the_owner_only() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            Some(path.clone()),
        )
        .with_state_dir(tmp.path().join("state"));
        let nobody = HashSet::new();
        let lookups = || {
            [
                engine.domain_entry("x").map(drop),
                engine.domain_entry_scoped("x", &nobody).map(drop),
                engine.diagnostic_file_domains(Some("x")).map(drop),
            ]
            .map(|answer| answer.unwrap_err().to_string())
        };
        let plain = "domain 'x' not registered; registered: []";

        assert_eq!(lookups(), [plain; 3]);
        let missing = format!("{plain}; config file: {} (does not exist)", path.display());
        let said = crate::owner_call::within(async { lookups() }).await;
        assert_eq!(said, [missing.as_str(); 3]);

        std::fs::write(&path, "domains: {}\n").unwrap();
        assert_eq!(lookups(), [plain; 3]);
        let read = format!("{plain}; config file: {}", path.display());
        let said = crate::owner_call::within(async { lookups() }).await;
        assert_eq!(said, [read.as_str(); 3]);
    }

    /// The error of a failed restore is kept and read by an admin over HTTP
    /// later, whoever's call it failed in.
    #[tokio::test]
    async fn a_kept_restore_error_does_not_name_the_config_file() {
        let store = crystalline_index::TursoStore::open_in_memory()
            .await
            .unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            None,
        );
        let failed = unknown(Some(ConfigNote::Read(PathBuf::from("/srv/config.yaml"))));
        engine.settle_restore_attempt("x", &Err(failed), std::time::Instant::now());
        let kept = engine.reflection_restore_progress("x").to_string();
        assert!(kept.contains("not registered"), "{kept}");
        assert!(!kept.contains("/srv/config.yaml"), "{kept}");
    }
}

// The `impl Engine` sections, one file each; FILES in the split script
// lists them in the order they stood in the single engine.rs.
mod adopt_names;
mod asset_home;
mod automation;
pub use asset_home::{ASSET_EXISTS, MOVE_ONTO_A_FILE};
pub(crate) use asset_home::{AssetHome, ReplaceRule, WrittenAsset, same_bytes};
pub use automation::{Delivery, WEBHOOK_NO_SECRET, WebhookTarget, asking_mounts};
pub use freshness::{PageClock, page_clocks_in};
pub use uploads::{file_answer, is_text_file_mime, upload_bytes};
mod attachments;
mod backup_editors;
pub use backup_editors::DisplayNames;
mod close_folders;
pub use close_folders::FolderProbe;
mod config_look;
pub use config_look::{ConfigLook, RemovalStep};
mod configure;
mod content_frontmatter;
mod context;
mod contradictions;
pub use contradictions::run_contradiction_worker;
mod decisions;
pub use decisions::{AGENT_DECIDES_NOTHING, REMOTE_APPLY_REFUSAL};
mod provision_bundle;
pub use provision_bundle::{BundleFile, ProvisionBundle};
mod delete;
mod disclosure;
mod dismiss;
mod doc_file;
mod draft_conflicts;
pub use crate::draft_merge::DraftConflictKind;
use crate::draft_merge::{
    DraftStep, SharedFate, answers_at_path, has_landed, merged_key, settle_shared,
};
#[allow(unused_imports)] // the Reflection verbs (Task 12) use the rest
use doc_file::{
    FileLock, Swap, SwapRefused, check_swap, is_case_only_rename, read_opt, read_stamped,
    remove_if_there,
};
pub use draft_conflicts::{
    DraftConflict, TEAM_CHANGED_SINCE, TEAM_SIDE_ABSENT, TEAM_SIDE_UNREADABLE,
};
pub use origins::{CONFLICTS_UNREADABLE, not_among_drafts};

/// The moments in a fold a test can step into with `Engine::at_next_fold_step`.
/// The type is in every build, since the fold names its steps wherever it
/// runs; only a test build has the hook that acts on them, and elsewhere
/// each step is a call that does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldStep {
    /// Just before the review key comes off.
    KeyOff,
    /// After the rooms closed with the key off, before the second checks.
    RoomsClosed,
    /// After the second checks, before the first fold is written.
    Checked,
}

/// What a test runs at a [`FoldStep`].
#[cfg(any(test, feature = "testing"))]
pub type FoldHook =
    Box<dyn FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send>;
mod domain_add;
mod domain_settings;
mod domains;
mod edit;
mod evolve;
mod fence;
mod freshness;
mod github;
pub use github::{
    GITHUB_OFF_PLAIN, LinkAppRefusal, LinkSetupReason, NO_CLIENT_SECRET_TO_LINK,
    OAUTH_IDENTITY_UNDER_APP, UNATTENDED_LINK, neutral_refusal_text, plain_refusal_text,
};
mod github_access;
pub use github_access::{
    CLOSE_GRACE, CONFIRM_TIMEOUT, ClosedDomain, FRESH_FOR, GithubEventOutcome, GithubGovernor,
    GithubPerson, Invalidate, RETRY_AFTER_FAILURE, RepoReaders, STALE_FOR, as_mcp_call, level_for,
};
mod github_app;
pub use github_app::{
    APP_ALREADY_CONFIGURED, APP_FROM_ENV, AppClock, AppHome, AppRemoval, GithubAppStatus,
    SettledApp, UnusableApp, marker_names_host, presence_from_lookup,
};
#[cfg(any(test, feature = "testing"))]
pub use github_app::{AppKeychainSeam, AppLookupFn};
mod history;
pub use history::HistoryPage;
mod kept;
mod mark_stale;
mod move_;
mod name_report;
mod names;
mod origins;
pub use origins::{OriginSchedule, READERS_REQUIRED, leave_out_for_non_admin};
mod page_life;
mod page_view;
mod personal;
pub use personal::{
    FACTS_CAP, NotOwnerPrivate, caller_is_owner, older_server_run_sentence, owner_account,
};
mod read;
pub use page_life::RETIRED_STATUS;
mod reconcile;
pub use reconcile::{PageReconcile, ReconcileOutcome};
mod reflect;
pub use reflect::{REFLECT_GUIDANCE, STRUCTURE_HINT};
mod reflection;
mod reflection_assets;
mod reflection_restore;
mod reflection_takeover;
pub(crate) mod share_job;
pub use fence::KEPT_HERE;
pub use reflection::{
    ANONYMOUS_COMMENT, ANOTHER_INSTANCE, REFUSED_ELSEWHERE_START, REFUSED_HOMELESS,
    REFUSED_HOSTED_START, REFUSED_NOT_BY_A_COMMAND, REFUSED_OFF_START, REFUSED_PENDING,
    REFUSED_PENDING_NAMED, REFUSED_PENDING_SPELLINGS, REFUSED_PENDING_UNOPENED,
    REFUSED_PENDING_UNREADABLE, REFUSED_RESTORING, REFUSED_UNCONNECTED_TEAM, ROOM_READ_NOTE,
    ROOM_WAITING_NOTE, ReflectionSearch, SectionAuthors, TARGET_TAKEN,
};
pub use reflection_assets::WrittenReflectionAsset;
pub use reflection_takeover::{BackupChoice, ConfirmedTakeover, TakeoverMode};
pub use share_job::{
    SHARE_SHUTDOWN_WAIT, SHARE_WAIT, ShareJob, ShareJobState, ShareRequest, ShareRun, ShareStep,
};
mod manifest_rename;
mod rename_domain;
mod root_pin;
pub use root_pin::PinCause;
mod review_mode;
pub(crate) use review_mode::{folder_may_fold_case, page_folds_case};
#[cfg(test)]
mod index_files_tests;
mod schemas;
mod search;
mod skill_engrams;
pub(crate) use skill_engrams::is_skill_text;
mod skills_catalog;
mod sources;
mod sweep_gate;
#[cfg(any(test, feature = "testing"))]
pub use sweep_gate::{SweepHook, SweepPiece, SweepWatch};
mod sync;
mod threads;
mod transfer;
mod uploads;
mod validate;
mod visibility_memo;
mod write;
mod write_block;

/// Rank a context slice by personalized PageRank so the neighbors on the
/// shortest, best-connected paths back to the seeds surface first.
///
/// The random walk teleports to the seeds (uniform over the seeds present in
/// the slice), so mass concentrates near them and decays with graph distance.
/// Power iteration over a dense, ascending-id index keeps the result
/// deterministic: every accumulation runs over `Vec`s in that fixed order,
/// never over a `HashMap`.
///
/// The adjacency is symmetric - every [`GraphEdge`] contributes both
/// directions - so a pair joined by more than one edge (a relation plus a
/// wikilink, or reciprocal relations) is counted once per edge and conducts
/// proportionally more mass. That double counting is deliberate and is the
/// seam where per-edge-kind weighting would slot in later.
fn context_rank(slice: &GraphSlice, seed_ids: &HashSet<i64>) -> HashMap<i64, f64> {
    // Dense, ascending-id index: id -> position in the fixed-order Vecs.
    let mut ids: Vec<i64> = slice.nodes.iter().map(|n| n.id.0).collect();
    ids.sort_unstable();
    let n = ids.len();
    if n == 0 {
        return HashMap::new();
    }
    let index: HashMap<i64, usize> = ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();

    // Symmetric adjacency; skip an edge whose endpoint is not in the node map
    // (defensive, the store returns only in-slice edges).
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for e in &slice.edges {
        if let (Some(&a), Some(&b)) = (index.get(&e.from.0), index.get(&e.to.0)) {
            adj[a].push(b);
            adj[b].push(a);
        }
    }
    // Pin accumulation order: the edge-collection SQL has no ORDER BY, so
    // `slice.edges` order is not guaranteed identical across backends or
    // calls. Sorting each adjacency list makes the inbound-sum order (and so
    // the ranking) bit-identical regardless of edge collection order.
    // Multi-edge duplicates (deliberate weight) are preserved; only their
    // order becomes canonical.
    for list in &mut adj {
        list.sort_unstable();
    }

    // Teleport vector: uniform over the seeds present in the slice; fall back
    // to uniform over every node when no seed made it in (defensive, so the
    // iteration still converges).
    let mut teleport = vec![0.0f64; n];
    let seed_positions: Vec<usize> = ids
        .iter()
        .enumerate()
        .filter(|(_, id)| seed_ids.contains(id))
        .map(|(i, _)| i)
        .collect();
    if seed_positions.is_empty() {
        let uniform = 1.0 / n as f64;
        for t in teleport.iter_mut() {
            *t = uniform;
        }
    } else {
        let share = 1.0 / seed_positions.len() as f64;
        for &i in &seed_positions {
            teleport[i] = share;
        }
    }

    // Power iteration from the teleport distribution.
    let mut rank = teleport.clone();
    let mut next = vec![0.0f64; n];
    for _ in 0..CONTEXT_MAX_ITERATIONS {
        // Mass stranded on zero-degree nodes (only an isolated seed can be one,
        // since every non-seed entered the slice over an edge) is redistributed
        // over the teleport vector so no mass leaks out of the system.
        let dangling: f64 = (0..n).filter(|&i| adj[i].is_empty()).map(|i| rank[i]).sum();
        for i in 0..n {
            let inbound: f64 = adj[i].iter().map(|&j| rank[j] / adj[j].len() as f64).sum();
            next[i] = (1.0 - CONTEXT_DAMPING) * teleport[i]
                + CONTEXT_DAMPING * inbound
                + CONTEXT_DAMPING * dangling * teleport[i];
        }
        let delta: f64 = (0..n).map(|i| (next[i] - rank[i]).abs()).sum();
        rank.copy_from_slice(&next);
        if delta < CONTEXT_TOLERANCE {
            break;
        }
    }

    ids.into_iter().zip(rank).collect()
}

/// What a second connect call adds to the outstanding flow's guidance: the
/// way to give up on a code the person cannot use. Appended only on that
/// branch (see [`Engine::start_device_connect`]), so a first connect never
/// advertises abandoning a code nobody has tried yet.
const RESTART_SENTENCE: &str = "If this code is not usable - it was never seen, or it has gone \
                                stale - call configure again with connect \"github\" and restart \
                                true to abandon it and get a fresh one.";

/// The one-line status paired with `github_enabled` in a fresh connect
/// response (see [`Engine::connect_with_token`] and
/// [`Engine::start_device_connect`]), so an agent narrates enablement from
/// the response data instead of inferring it from tool wording; connecting
/// and enabling `github.enabled` are independent of each other and either
/// order works. `pending` distinguishes a device flow that just started and
/// is still waiting on the user to confirm the code from a personal access
/// token connect that already landed.
fn connect_enablement_note(enabled: bool, pending: bool) -> &'static str {
    match (enabled, pending) {
        (true, true) => {
            "GitHub collaboration is enabled; once the code is confirmed team domains are ready to add."
        }
        (true, false) => "GitHub collaboration is enabled; team domains are ready to add.",
        (false, true) => {
            "Connecting works with github.enabled off; set it to true with configure when you want team domains."
        }
        (false, false) => {
            "Connected with github.enabled off; set it to true with configure when you want team domains."
        }
    }
}

/// The GitHub connection as a settings screen needs it: never any token
/// material, only where the credential lives and who it authenticates.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GithubConnection {
    /// The github.enabled switch (team tools and polling).
    pub enabled: bool,
    pub connected: bool,
    /// The account login, when connected.
    pub user: Option<String>,
    /// "keyring" | "file" | "environment", when connected; "GitHub App"
    /// when only the instance's GitHub App connects it (then `user` is the
    /// App's bot login, when known).
    pub token_store: Option<String>,
    /// A device flow waiting for the browser side.
    pub pending: Option<GithubPending>,
    /// The once-reported failure of the last device flow (expired, denied);
    /// present on exactly one status read, then cleared.
    pub error: Option<String>,
}

/// The half of a running device flow a surface has to show: the code, where
/// to enter it, and how long is LEFT to do so.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GithubPending {
    pub user_code: String,
    pub verification_url: String,
    /// Seconds REMAINING before the code expires, recomputed on every read
    /// and saturating at 0 - not the flow's original lifetime. A caller that
    /// polls therefore watches it fall, which is what distinguishes a live
    /// sign-in from a wedged one; a countdown in a UI can simply start from
    /// this number.
    pub expires_in_secs: u64,
}

/// One account's own GitHub identity, as the profile card that manages it
/// renders and polls it. Carries no token material - only whose identity it is,
/// whether one is on file, the login it authenticated as, since when and where
/// it lives.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GithubIdentity {
    /// The crystalline account this identity belongs to.
    pub account: String,
    /// Whether a personal credential is on file for that account.
    pub connected: bool,
    /// The GitHub login it authenticated as, when connected.
    pub login: Option<String>,
    /// When the credential was stored, for the card's "connected since".
    #[serde(with = "time::serde::stamp_option")]
    pub connected_at: Option<Stamp>,
    /// "keyring" | "file", when connected. Never "environment": the
    /// environment supplies the machine's credential and never a personal one.
    pub token_store: Option<String>,
    /// This account's device flow waiting for the browser side.
    pub pending: Option<GithubPending>,
    /// The once-reported failure of this account's last device flow.
    pub error: Option<String>,
    /// Set only by a disconnect that went through the App unlink and could
    /// not revoke the token at GitHub: [`UNLINKED_NOT_REVOKED`].
    pub warning: Option<String>,
}

/// One account's link to a GitHub account, as the profile and the CLI show
/// it. Carries no token material: who the account is linked to, since when,
/// whether the user token is still live, and the device flow's poll.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GithubLinkView {
    /// Whose identity shares on this instance run on: `instance` or
    /// `personal`, the mode in effect.
    pub share_identity: String,
    /// Whether the account is linked.
    pub linked: bool,
    /// The GitHub login last seen for the linked id.
    pub login: Option<String>,
    /// GitHub's numeric user id.
    pub github_id: Option<u64>,
    /// The GitHub host of the link: `github.com` or the Enterprise Server
    /// host.
    pub host: Option<String>,
    /// When the link was made.
    #[serde(with = "time::serde::stamp_option")]
    pub linked_at: Option<Stamp>,
    /// False once the user token is known to be gone (revoked, or its
    /// refresh token expired): the link stays and the person links again to
    /// share personally.
    pub token_live: bool,
    /// This account's link device flow waiting for the browser side.
    pub pending: Option<GithubPending>,
    /// The once-reported failure of this account's last link device flow.
    pub error: Option<String>,
    /// Whether this instance has a GitHub App to link through, usable or
    /// refused (a refused one still means the person should link, once an
    /// admin fixes it). The profile picks its GitHub card by this.
    pub app_configured: bool,
}

/// What [`Engine::unlink_github`] did, so a surface can tell the person
/// whether the token still works at GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubUnlink {
    /// The account had no link; nothing was touched.
    NotLinked,
    /// The link and its token are gone here, and GitHub revoked the token
    /// (or no token was left to revoke).
    Unlinked,
    /// The link and its token are gone here, but the token could not be
    /// revoked at GitHub (unreachable, refused, or the App has no client
    /// secret), so it stays valid there until it expires.
    NotRevoked,
}

impl GithubUnlink {
    /// The sentence to tell the person, when there is one:
    /// [`UNLINKED_NOT_REVOKED`] for [`GithubUnlink::NotRevoked`].
    pub fn warning(self) -> Option<&'static str> {
        match self {
            GithubUnlink::NotRevoked => Some(UNLINKED_NOT_REVOKED),
            GithubUnlink::NotLinked | GithubUnlink::Unlinked => None,
        }
    }
}

/// What an unlink tells the person when GitHub did not revoke the token.
pub const UNLINKED_NOT_REVOKED: &str = "unlinked here; GitHub could not be reached to revoke the token, revoke it in your GitHub settings";

/// One in-flight GitHub device-flow sign-in, held by
/// [`Engine::pending_connect`] so a second `configure` connect call while
/// one is running reports the same code instead of starting another. The
/// background task started by [`Engine::start_device_connect`] writes its
/// result into `outcome` once, for the next `configure` call (any call, not
/// just a connect) to observe and clear.
struct PendingConnect {
    /// Whose credential this flow will store into when it lands. The slot is
    /// engine-wide and there is exactly one, so without this tag an instance
    /// sign-in and a person's sign-in could report - and clear - each other's
    /// outcome. Every read of the slot is filtered by it (see
    /// [`Engine::pending_view_for`] and
    /// [`Engine::take_finished_pending_for`]), and a connect for a different
    /// identity while one is running is refused rather than joined (see
    /// [`Engine::begin_device_flow`]).
    identity: TokenIdentity,
    /// The short code the user types in at `verification_url`.
    user_code: String,
    /// Where the user confirms the code.
    verification_url: String,
    /// How many seconds from when the flow started it stops being valid.
    /// Never reported as such: every surface reports what is LEFT of it,
    /// derived here against `started_at` (see [`Engine::pending_view_for`]).
    expires_in_secs: u64,
    /// When the flow started, so a pending view counts down instead of
    /// repeating the original expiry on every call. A frozen number is what
    /// made a live sign-in look stuck; a falling one is the cheapest possible
    /// proof that the flow is still running.
    ///
    /// `tokio::time::Instant` rather than `std::time::Instant` deliberately:
    /// the daemon's clock here is the runtime's, so a test can pause it and
    /// advance it rather than sleeping through a real code lifetime.
    started_at: tokio::time::Instant,
    /// The background task running this flow, so a restart can abandon it
    /// rather than leave it to land on top of the fresh sign-in. Filled in
    /// immediately after the spawn (the handle does not exist yet when this
    /// record is built), and `None` only in that instant.
    abort: Option<tokio::task::AbortHandle>,
    /// What to do after the code is entered and how to tell whether it
    /// landed, computed once at flow start from that flow's own auth base
    /// (see [`crystalline_remote::github::auth::confirmation_guidance`]) so
    /// a GHES sign-in and a github.com one each carry their own applications
    /// url. Read back by every surface that reports this pending flow.
    next_steps: String,
    /// `None` while still waiting on the user; set once by the background
    /// task that runs the flow to completion, to either the signed-in login
    /// or the error that ended the flow (expired, declined, offline).
    outcome: Arc<std::sync::Mutex<Option<std::result::Result<String, RemoteError>>>>,
}

/// A flow whose record goes is stopped with it, on every path: a task left
/// running would save its token later, under a name that may have changed hands
/// by then.
impl Drop for PendingConnect {
    fn drop(&mut self) {
        if let Some(abort) = &self.abort {
            abort.abort();
        }
    }
}

impl PendingConnect {
    /// How many seconds of this code's life are left, saturating at 0. The
    /// one place the countdown is computed, so the MCP view and the REST one
    /// can never report different numbers for the same flow.
    fn remaining_secs(&self) -> u64 {
        self.expires_in_secs
            .saturating_sub(self.started_at.elapsed().as_secs())
    }

    /// What a caller is shown about this flow: the code, where to type it, how
    /// long it lives and what to do next.
    ///
    /// A method on the record rather than on the engine, so the answer can be
    /// built from a record in hand as well as from one read back out of the
    /// slot - which is what keeps a flow that HAS started from being reported
    /// as no flow when something clears the slot in between.
    fn view(&self) -> Value {
        json!({
            "pending": true,
            "user_code": self.user_code,
            "verification_url": self.verification_url,
            "expires_in_secs": self.remaining_secs(),
            "next_steps": self.next_steps,
        })
    }
}

/// How a connect flow persists a freshly issued token: where it writes and the
/// cache it refreshes afterwards, bundled so both the inline
/// [`Engine::connect_with_token`] path and the spawned
/// [`Engine::start_device_connect`] task save through exactly one code path.
/// Built by [`Engine::github_save_plan`]; the device-flow task owns its plan by
/// value (an `Arc` handle to the cache plus an owned host and target),
/// mirroring how the pending outcome slot is moved into that task.
struct TokenSavePlan {
    /// Whose credential this write is: the machine's, or one person's. Decides
    /// the store the token lands in and the cache slot refreshed after it.
    identity: TokenIdentity,
    /// The token host this connect targets, `None` for GitHub.com. Owned so
    /// the plan survives the move into the device-flow task.
    host: Option<String>,
    /// Where the write lands.
    target: SaveTarget,
    /// The engine's token cache, refreshed after a successful write so the
    /// next `github_credential` serves the new identity with no keychain read.
    cache: Arc<std::sync::Mutex<HashMap<String, CachedGithub>>>,
    /// The account this write belongs to, for a person's credential on an
    /// engine that keeps accounts. [`save_off_runtime`] asks it before the save.
    owner: Option<TokenOwner>,
    /// Held across the check and the save. See [`Engine::token_writes`].
    gate: Arc<tokio::sync::Mutex<()>>,
}

/// Which account a personal token write began for. The name alone says nothing:
/// a name can be freed and made again while a sign-in or a renewal is running.
#[derive(Clone)]
struct TokenOwner {
    access: Arc<crate::scope::DomainAccess>,
    name: String,
    /// [`crate::auth_store::AuthStore::account_born`] when the write began.
    born: Option<String>,
    /// The machine owner and an agent identity with no account: a name with no
    /// account is right for them, as long as it stays that way.
    no_account_is_right: bool,
}

impl TokenOwner {
    /// Refuses unless the name still holds the account the write began for. A
    /// read that fails refuses too: a token never lands on a guess.
    async fn refuse_if_changed(&self) -> std::result::Result<(), RemoteError> {
        let name = &self.name;
        let now = self.access.account_born(name).await.map_err(|e| {
            tracing::warn!("the account '{name}' could not be read before a token save: {e:#}");
            RemoteError::Refused(format!(
                "the account '{name}' could not be read, so this sign-in saved nothing"
            ))
        })?;
        if now == self.born && (now.is_some() || self.no_account_is_right) {
            return Ok(());
        }
        Err(RemoteError::Refused(format!(
            "the account '{name}' no longer exists, so this sign-in saved nothing"
        )))
    }
}

/// Where a [`TokenSavePlan`] writes: a fixed file under a test override, or a
/// real `save_resolving` that writes through the keychain and lands in a file
/// only when the keychain write itself fails.
enum SaveTarget {
    /// The test token-directory override's file store for this identity.
    File(TokenStore),
    /// Production: `save_resolving` under this origins state directory.
    Resolve {
        /// The origins state directory the file fallback lives under.
        fallback_dir: PathBuf,
    },
}

/// How a credential's owner is named in a log line: `instance` for the
/// machine's own, `personal:<account>` for one person's. Never a token, never
/// a device code - just enough to tell two concurrent sign-ins apart in a
/// daemon log a colleague pastes into a support thread.
fn identity_label(identity: &TokenIdentity) -> String {
    match identity {
        TokenIdentity::Instance => "instance".to_string(),
        TokenIdentity::Personal(name) => format!("personal:{name}"),
    }
}

/// Runs a [`TokenSavePlan`] on the blocking pool, so the OS keychain write it
/// performs never occupies an async worker. `crystalline_remote::token` bounds
/// every keychain call at fifteen seconds, so this cannot park a blocking
/// thread forever either; the two together are why a wedged keychain now
/// degrades a sign-in instead of freezing the daemon.
///
/// A panic in the save is reported as a credential failure rather than
/// unwrapped: the caller is a background flow whose whole job is to land an
/// outcome, and a task that disappeared without one is exactly the silence
/// this change exists to remove.
///
/// **The one place a token write is checked**, so every late writer meets it: a
/// device flow, a link, a pasted token, a renewal. The gate is held across the
/// check and the save and travels into the blocking closure, so a caller that is
/// aborted in the middle does not let a sweep run beside a save that has started.
///
/// The check runs a second time after the save, for what the gate cannot see:
/// `crystalline users remove` in another process. A token that lost that race is
/// taken back out.
async fn save_off_runtime(
    plan: TokenSavePlan,
    token: StoredToken,
) -> std::result::Result<(), RemoteError> {
    let held = Arc::new(plan.gate.clone().lock_owned().await);
    let owner = plan.owner.clone();
    if let Some(owner) = &owner {
        owner.refuse_if_changed().await?;
    }
    // Where the token landed is only known after the write - `save_resolving`
    // falls through to the file store on its own - so the line is emitted
    // here, back on the runtime, rather than inside the blocking closure.
    // Both connect paths save through this function, so both get the line.
    let identity = identity_label(&plan.identity);
    let cache = plan.cache.clone();
    let key = credential_cache_key(&plan.identity, plan.host.as_deref());
    let written = token.access_token.clone();
    let in_save = held.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let _held = in_save;
        plan.save(&token)
    })
    .await;
    match saved {
        Ok(Ok(store)) => {
            tracing::info!(identity = %identity, store, "github token saved");
        }
        Ok(Err(e)) => return Err(e),
        Err(e) => {
            return Err(RemoteError::Credential {
                detail: format!("could not save the GitHub token: {e}"),
            });
        }
    }
    if let Some(owner) = &owner
        && let Err(refused) = owner.refuse_if_changed().await
    {
        take_back_saved_token(cache, key, written).await;
        return Err(refused);
    }
    drop(held);
    Ok(())
}

/// Deletes a token [`save_off_runtime`] just saved for an account that went while
/// it did, if the store still holds that token and not a later one.
async fn take_back_saved_token(
    cache: Arc<std::sync::Mutex<HashMap<String, CachedGithub>>>,
    key: String,
    written: String,
) {
    let Some(entry) = cache.lock().unwrap().remove(&key) else {
        return;
    };
    let undone = tokio::task::spawn_blocking(move || {
        let held = entry.store.load()?;
        if held.is_some_and(|token| token.access_token == written) {
            entry.store.delete()?;
        }
        Ok::<(), RemoteError>(())
    })
    .await;
    if !matches!(undone, Ok(Ok(()))) {
        tracing::warn!(
            "a GitHub token saved for an account that went at the same moment could not be taken back; it is deleted when an account is next made under that name"
        );
    }
}

impl TokenSavePlan {
    /// Writes `token` once (through the override file or `save_resolving`) then
    /// refreshes this host's cache entry, so the very next `github_credential`
    /// serves the new identity without another keychain read. A connect is
    /// therefore one keychain write and zero reads.
    ///
    /// Answers WHERE the token landed (`"keyring"` or `"file"`), which only
    /// this call knows: `save_resolving` falls through to the file store by
    /// itself when the keychain refuses or does not answer in time.
    /// [`save_off_runtime`] turns that into the one "token saved" log line.
    fn save(&self, token: &StoredToken) -> std::result::Result<&'static str, RemoteError> {
        let store = match &self.target {
            SaveTarget::File(store) => {
                store.save(token)?;
                store.clone()
            }
            SaveTarget::Resolve { fallback_dir } => TokenStore::save_resolving_for(
                &self.identity,
                self.host.as_deref(),
                fallback_dir,
                token,
            )?,
        };
        // This identity's own slot, never a fixed one: a personal connect that
        // refreshed the instance entry would both strand the stale personal
        // client (the very next share would use the token just replaced) and
        // hand the machine's reads somebody's personal credential.
        let kind = store.kind();
        let key = credential_cache_key(&self.identity, self.host.as_deref());
        self.cache.lock().unwrap().insert(
            key,
            CachedGithub {
                store,
                token: token.clone(),
            },
        );
        Ok(kind)
    }
}

/// The requested settings action for [`Engine::configure`], mirroring the
/// ctl `configure` command's `action` field. The MCP `configure` tool also
/// drives `Set`/`Unset` through this same method, once per key, for its
/// richer `set`/`unset` maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigureAction {
    /// Show every registry setting's effective value.
    Show,
    /// Set `key` to the string `value`, validating type and bounds.
    Set {
        /// The dotted setting key.
        key: String,
        /// The value to parse and apply.
        value: String,
    },
    /// Reset `key` to its default.
    Unset {
        /// The dotted setting key.
        key: String,
    },
}

impl From<settings::SettingsError> for EngineError {
    fn from(e: settings::SettingsError) -> Self {
        EngineError::Invalid(e.to_string())
    }
}

/// The requested provisioning action for [`Engine::provision`], mirroring
/// the ctl `provision` command's `action` field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionAction {
    /// Report every domain's decision and every installed harness's counts,
    /// writing nothing.
    Status,
    /// Opt `domain` in, then reconcile: everything it ships is installed
    /// except optional artifacts that were not taken. It replaces a pick made
    /// with `take` or `skip`, but keeps the optional artifacts that were
    /// taken.
    Allow {
        /// The domain to opt in.
        domain: String,
    },
    /// Opt `domain` out (`provision: false`), then reconcile - this removes
    /// any artifacts it previously shipped. It replaces any pick.
    Deny {
        /// The domain to opt out.
        domain: String,
    },
    /// Install the named artifacts of `domain` (`<kind>/<name>` keys), then
    /// reconcile. On a domain with no decision yet only these are installed.
    Take {
        /// The domain to pick from.
        domain: String,
        /// The artifact keys to install.
        artifacts: Vec<String>,
    },
    /// Leave the named artifacts of `domain` out, then reconcile. On a domain
    /// with no decision yet everything else is installed.
    Skip {
        /// The domain to pick from.
        domain: String,
        /// The artifact keys to leave out.
        artifacts: Vec<String>,
    },
    /// Reconcile every already opted-in domain's artifacts, without
    /// changing any decision.
    Apply,
}

impl ProvisionAction {
    /// The domain a decision names, with the change and the artifact names
    /// it carries; `None` for `Status` and `Apply`.
    pub fn decision(&self) -> Option<(&str, SelectionChange, &[String])> {
        match self {
            ProvisionAction::Allow { domain } => Some((domain, SelectionChange::Allow, &[])),
            ProvisionAction::Deny { domain } => Some((domain, SelectionChange::Deny, &[])),
            ProvisionAction::Take { domain, artifacts } => {
                Some((domain, SelectionChange::Take, artifacts))
            }
            ProvisionAction::Skip { domain, artifacts } => {
                Some((domain, SelectionChange::Skip, artifacts))
            }
            ProvisionAction::Status | ProvisionAction::Apply => None,
        }
    }
}

/// The artifact listing a decision about `entry` needs, read before any
/// configuration lock is taken: what
/// [`crystalline_core::provision::list_artifacts`] reports for a file domain,
/// and an empty report for `deny` (which reads no listing), for a virtual
/// domain and for a domain that is not registered (the seam refuses both).
#[doc(hidden)]
pub fn decision_listing(
    domain: &str,
    entry: Option<&DomainEntry>,
    change: SelectionChange,
) -> ArtifactListingReport {
    match entry {
        Some(entry) if change != SelectionChange::Deny && !entry.is_virtual() => {
            crystalline_core::provision::list_artifacts(domain, entry)
        }
        _ => ArtifactListingReport::default(),
    }
}

/// Whether a person with no decision about `entry`'s domain runs on the
/// default its MANIFEST sets (`provisioning: allow`). Never for a virtual
/// domain.
#[doc(hidden)]
pub fn domain_default_allows(entry: &DomainEntry) -> bool {
    crystalline_core::provision::EffectiveDecision::of(None, entry).is_default()
}

/// The refusal of a machine decision about a domain the environment variable
/// `var` defines: the overlay builds its entry from the variable each time,
/// so a decision in `config.yaml` would be lost. Where the domain's MANIFEST
/// sets the default (`domain_allows`) it says so too, since that is what
/// decides for this machine. One text for the daemon and the static fallback.
#[doc(hidden)]
pub fn env_domain_decision_refusal(domain: &str, var: &str, domain_allows: bool) -> String {
    let mut text = format!(
        "domain '{domain}' is defined by the environment variable {var}; unset it to manage this domain in the config file"
    );
    if domain_allows {
        text.push_str(
            ". Until then the domain's MANIFEST decides what this machine gets: it says `provisioning: allow`",
        );
    }
    text
}

/// Record a change to `name`'s provisioning decision directly on `file`.
///
/// The one seam [`Engine::provision`]'s daemon path and
/// `client::provision`'s static fallback both mutate a config through, so the
/// two can never diverge on what counts as "unregistered" or "virtual", or on
/// the decision a change writes. It computes the new decision with
/// [`crystalline_core::provision::change_selection`] and stores it
/// normalized. `listing` comes from [`decision_listing`], which the caller
/// runs before it takes any configuration lock, so no filesystem walk runs
/// under a lock every reader waits on. `domain_allows` is read before the
/// lock too ([`domain_default_allows`]): whether the domain's MANIFEST sets
/// the default, where a change to a domain with no stored decision starts
/// from everything allowed, as it is installed until now.
///
/// Errors with [`EngineError::UnknownDomain`] naming every domain `file` does
/// carry when `name` is not one of them, with [`EngineError::Invalid`] when
/// `name` is a virtual domain (it has no filesystem root to ship artifacts
/// from, so no decision is recorded), and with [`EngineError::Invalid`]
/// carrying `change_selection`'s sentence when an artifact name is refused.
/// On any error `file` is left as it was.
#[doc(hidden)]
pub fn set_domain_provision(
    file: &mut GlobalConfig,
    name: &str,
    change: SelectionChange,
    names: &[String],
    listing: &ArtifactListingReport,
    domain_allows: bool,
) -> Result<SelectionOutcome> {
    let Some(entry) = file.domains.get(name) else {
        return Err(EngineError::UnknownDomain {
            domain: name.to_string(),
            registered: file.domains.keys().cloned().collect(),
            config: None,
        });
    };
    if entry.is_virtual() {
        return Err(virtual_decision_refusal(name));
    }
    let current = match &entry.provision {
        None if domain_allows => Some(Provision::all()),
        stored => stored.clone(),
    };
    let outcome = crystalline_core::provision::change_selection(
        name,
        current.as_ref(),
        change,
        names,
        &listing.artifacts,
        &listing.present_kinds,
    )
    .map_err(EngineError::Invalid)?;
    file.domains.get_mut(name).unwrap().provision = Some(outcome.decision.clone());
    Ok(outcome)
}

/// The refusal of a decision about the virtual domain `name`: it has no
/// filesystem root to ship artifacts from, so no decision is recorded. One
/// sentence for every holder, so a member and the machine are refused alike.
#[doc(hidden)]
pub fn virtual_decision_refusal(name: &str) -> EngineError {
    EngineError::Invalid(format!(
        "domain '{name}' is virtual; virtual domains have no files to provision, so no decision was recorded"
    ))
}

/// Add what a decision did to an apply report: the top-level `decided`
/// object (`{"domain", "decision", "selection"}`, `selection` as in the
/// status report), the notes
/// [`crystalline_core::provision::change_selection`] raised, and, when the
/// decision is written as a map, one notice that older Crystalline versions
/// cannot read it. The decision's notices come before the reconcile's. Every
/// one names the domain between backticks, so the hidden-domain notice
/// filter keeps working. Shared by the daemon and the static fallback so
/// their answers cannot diverge.
#[doc(hidden)]
pub fn decorate_decided(value: &mut Value, domain: &str, outcome: &SelectionOutcome) {
    decorate_decision(value, domain, outcome, DecisionStore::ConfigYaml);
}

/// Where a decision was written, which decides whether the notice about
/// older versions applies: it is about `config.yaml` alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecisionStore {
    /// This machine's `config.yaml`.
    ConfigYaml,
    /// An account's own rows on this server, which no older binary reads.
    Account,
}

/// [`decorate_decided`] for a decision kept in `store`.
pub(crate) fn decorate_decision(
    value: &mut Value,
    domain: &str,
    outcome: &SelectionOutcome,
    store: DecisionStore,
) {
    let mut notices: Vec<Value> = outcome
        .notes
        .iter()
        .map(|note| Value::String(decision_note(domain, note)))
        .collect();
    if store == DecisionStore::ConfigYaml && outcome.writes_map() {
        notices.push(Value::String(older_versions_notice(domain)));
    }
    let Value::Object(map) = value else {
        return;
    };
    map.insert(
        "decided".to_string(),
        json!({
            "domain": domain,
            "decision": provision_decision_id(&outcome.decision),
            "selection": selection_json(Some(&outcome.decision)),
        }),
    );
    if let Some(existing) = map.get_mut("notices").and_then(Value::as_array_mut) {
        notices.append(existing);
    }
    map.insert("notices".to_string(), Value::Array(notices));
}

/// One note of [`crystalline_core::provision::change_selection`] as a
/// notice: a sentence that names `domain` between backticks. A note that
/// names it already ("the `harbor` domain is denied, ...") only gains a
/// capital and a full stop; any other ("`skills/x` is already on") also
/// gains "in `harbor`".
fn decision_note(domain: &str, note: &str) -> String {
    let mut chars = note.chars();
    let note = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
        None => String::new(),
    };
    if note.contains(&format!("`{domain}`")) {
        format!("{note}.")
    } else {
        format!("{note} in `{domain}`.")
    }
}

/// The notice a decision written as a map carries: a binary before 0.37.0
/// reads `provision` as a plain bool and fails to load such a config.
fn older_versions_notice(domain: &str) -> String {
    format!(
        "Older Crystalline versions cannot read the choice for the `{domain}` domain in `config.yaml`. `crystalline provision deny {domain}`, or `allow {domain}` when no optional artifact is taken, writes a value they read."
    )
}

/// The decision id ([`decision_id`]'s spelling) of a recorded decision.
fn provision_decision_id(decision: &Provision) -> &'static str {
    match decision {
        Provision::All { .. } => "allowed",
        Provision::Only(_) => "only",
        Provision::Deny => "denied",
    }
}

/// The lists of a decision as JSON: `null` for no decision and for plain
/// `true` or `false`, `{"except": [...], "also": [...]}` (both keys always
/// present) for a map of `except` and `also`, `{"only": [...]}` for `only`.
fn selection_json(decision: Option<&Provision>) -> Value {
    match decision {
        Some(Provision::All { except, also }) if !(except.is_empty() && also.is_empty()) => {
            json!({ "except": except, "also": also })
        }
        Some(Provision::Only(only)) if !only.is_empty() => json!({ "only": only }),
        _ => Value::Null,
    }
}

/// Serialize an [`crystalline_core::provision::ApplyReport`] into the JSON
/// shape both `Engine::provision`'s daemon path and `client::provision`'s
/// static fallback return, since neither the report nor its nested types
/// derive `Serialize` (the format crate keeps that derive off types whose
/// JSON shape a caller-facing envelope, not a Rust API, should own).
#[doc(hidden)]
pub fn apply_report_json(report: &crystalline_core::provision::ApplyReport) -> Value {
    let harnesses: Vec<Value> = report
        .harnesses
        .iter()
        .map(|(harness, actions)| {
            json!({
                "harness": harness.id(),
                "actions": actions.iter().map(artifact_action_json).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "harnesses": harnesses,
        "notices": report.notices,
        "pending": report.pending.iter().map(pending_domain_json).collect::<Vec<_>>(),
    })
}

/// Serialize a [`crystalline_core::provision::StatusReport`] into JSON, the
/// read-only sibling of [`apply_report_json`].
#[doc(hidden)]
pub fn status_report_json(report: &crystalline_core::provision::StatusReport) -> Value {
    json!({
        "domains": report.domains.iter().map(domain_status_json).collect::<Vec<_>>(),
        "harnesses": report.harnesses.iter().map(harness_status_json).collect::<Vec<_>>(),
        "pending": report.pending.iter().map(pending_domain_json).collect::<Vec<_>>(),
        "virtual_with_decision": report.virtual_with_decision,
    })
}

fn artifact_action_json(action: &crystalline_core::provision::ArtifactAction) -> Value {
    json!({ "target": action.target, "status": action_status_id(action.status) })
}

/// A stable snake_case id for one [`crystalline_core::provision::ActionStatus`]
/// variant, the wire and CLI-rendering spelling for what a reconcile did to
/// one artifact.
fn action_status_id(status: crystalline_core::provision::ActionStatus) -> &'static str {
    use crystalline_core::provision::ActionStatus::*;
    match status {
        Installed => "installed",
        Adopted => "adopted",
        ForeignKept => "foreign_kept",
        Updated => "updated",
        UpdatedBackup => "updated_backup",
        Removed => "removed",
        RetiredBackup => "retired_backup",
        McpAdded => "mcp_added",
        McpUpdated => "mcp_updated",
        McpRemoved => "mcp_removed",
        McpSkipped => "mcp_skipped",
        McpFailed => "mcp_failed",
        McpDeferred => "mcp_deferred",
    }
}

fn pending_domain_json(pending: &crystalline_core::provision::PendingDomain) -> Value {
    json!({ "domain": pending.domain, "counts": pending.counts })
}

fn domain_status_json(status: &crystalline_core::provision::DomainStatus) -> Value {
    json!({
        "domain": status.domain,
        "is_virtual": status.is_virtual,
        "decision": decision_id(status.decision),
        "declares": status.declares,
        "counts": status.counts,
        "parse_problems": status.parse_problems,
        "selection": selection_json(status.selection.as_ref()),
        "artifacts": status.artifacts.iter().map(artifact_state_json).collect::<Vec<_>>(),
        "stale": status.stale,
        "malformed": status.malformed,
    })
}

fn artifact_state_json(state: &crystalline_core::provision::ArtifactState) -> Value {
    json!({
        "key": state.key,
        "kind": state.kind.id(),
        "name": state.name,
        "optional": state.optional,
        "on": state.on,
    })
}

/// A stable snake_case id for one [`crystalline_core::provision::Decision`]
/// variant.
fn decision_id(decision: crystalline_core::provision::Decision) -> &'static str {
    use crystalline_core::provision::Decision::*;
    match decision {
        Allowed => "allowed",
        Only => "only",
        Denied => "denied",
        Default => "default",
        Undecided => "undecided",
    }
}

fn harness_status_json(status: &crystalline_core::provision::HarnessStatus) -> Value {
    json!({
        "harness": status.harness.id(),
        "installed_files": status.installed_files,
        "installed_mcps": status.installed_mcps,
        "drift": status.drift,
        "edited": status.edited,
        "orphaned": status.orphaned,
        "missing": status.missing,
        "covered_by": status.covered_by.map(|h| h.id()),
        "skills_over_mcp": status.skills_over_mcp,
    })
}

/// Build an engine that opens the store directly for a one-shot standalone CLI
/// command. Builds the embedding provider only when the command may need it.
/// Takes a [`LoadedConfig`] so the environment overlay reaches a standalone
/// command exactly as it reaches the daemon.
pub async fn open_standalone(
    loaded: LoadedConfig,
    db: &Path,
    want_embeddings: bool,
) -> anyhow::Result<Engine> {
    // The factory resolves the backend from the effective `database`, creates
    // the parent directory for a Turso file and unsizes the concrete store into
    // a `dyn Store`. `db` is the resolved `--db` override for the Turso arm.
    let store =
        crystalline_index::open_store(&loaded.effective.database(), Some(db), false).await?;
    open_standalone_with_store(loaded, store, want_embeddings).await
}

/// [`open_standalone`] over a store the caller opened: on Postgres a command
/// opens it with the settings of the database claim it holds (its tag and
/// fence), which this crate does not know about.
pub async fn open_standalone_with_store(
    loaded: LoadedConfig,
    store: Arc<StoreLock<dyn Store>>,
    want_embeddings: bool,
) -> anyhow::Result<Engine> {
    // A configuration document the caller attached is where this engine
    // persists; in file mode it is the config file, as it always was. Document
    // mode without the document is refused: such an engine would save into
    // the read-only base beside the instance that owns the document.
    if loaded.mode == crate::overlay::ConfigMode::Document && loaded.document.is_none() {
        anyhow::bail!(
            "the configuration is kept in the database and was not read yet, so no engine is opened over config.yaml alone"
        );
    }
    let persisted = loaded
        .document
        .is_some()
        .then(|| loaded.persisted())
        .transpose()?;
    let LoadedConfig {
        path,
        file,
        effective,
        overlay,
        base,
        ..
    } = loaded;
    // A standalone data command has no `--read-only` flag of its own, so the
    // mode comes purely from the effective `service.read_only` (config or
    // environment); a read-only config refuses CLI writes here the same way the
    // daemon refuses them over the socket. The resolved `path` is threaded
    // through so a domain registered mid-command persists to, and re-reads from,
    // the same file even when it came from `CRYSTALLINE_CONFIG`.
    let read_only = effective.read_only();
    let mut engine = Engine::new(store, file, None, Some(path))
        .with_read_only(read_only)
        .with_env_overlay(overlay);
    if let Some(persisted) = persisted {
        engine = engine.with_persisted(persisted, base)?;
    }
    // A one-shot command does not hold the state directory the way a daemon
    // does; the service's opener sets this while it takes the lock for a
    // recovery.
    engine.set_holds_state_dir(false);
    // On a database other instances share, a command acts as this machine:
    // it claims a file domain before a walk, as the daemon would, and gives
    // the lock back after it. Without an id it would walk no file domain.
    if engine.store.lock().await.shares_database() {
        let id = crystalline_core::config::read_or_create_instance_id()
            .map_err(|e| anyhow::anyhow!("could not read this machine's instance id: {e}"))?;
        let name = engine.config().instance_name();
        engine = engine
            .with_one_shot_instance_id(id)
            .with_instance_label(name);
    }
    // The daemonless engine is told where this machine's state directory is,
    // rather than leaving [`Engine::journal_state_dir`] to resolve it. Both
    // halves matter. In production it is the same path either way, and saying
    // it here is what keeps a one-shot `crystalline write` into a domain in
    // review mode able to mirror the draft it just wrote. Under the test seam
    // the resolver refuses instead of falling back, so without this line every
    // draft a CLI test writes would fail - and with it, the path resolves
    // inside whatever isolated `HOME` that test set, which is the same
    // directory `crystalline reindex --wipe` already restores drafts from.
    if let Ok(state) = crystalline_core::config::state_dir() {
        engine = engine.with_state_dir(state);
    }
    // A rename a stopped daemon or command left half done is NOT finished
    // here: that needs the ownership of the state directory a daemon holds,
    // which lives above this crate. The service's standalone opener takes it
    // and then calls [`Engine::finish_leftover_rename`].
    // Build the provider (which may download the model) only when the index
    // already holds embeddings for the active model, so a text or filter search
    // never triggers a surprise download. With no embeddings, search falls back
    // to text without a provider anyway.
    if want_embeddings {
        let has_embeddings = {
            let store = engine.store.lock().await;
            store
                .embedding_coverage()
                .await
                .map(|c| c.has_active_embeddings(&engine.model_id))
                .unwrap_or(false)
        };
        let snapshot = engine.config.read().unwrap().clone();
        if has_embeddings && let Some(provider) = build_provider(&snapshot).await {
            engine.set_provider(provider);
        }
    }
    Ok(engine)
}

/// Takes `embeddings.acceleration` for the process. The engine calls it while
/// it is built, once for each layer of the configuration, so a change of the
/// setting on a running engine waits for the next start.
fn take_acceleration(config: &GlobalConfig) {
    crystalline_index::device::set_acceleration_setting(config.acceleration_off());
}

/// The name of the configured embedding provider, `local` without a block.
fn configured_provider(config: &GlobalConfig) -> String {
    config
        .embeddings
        .as_ref()
        .map(|e| e.provider.trim().to_string())
        .unwrap_or_else(|| "local".to_string())
}

/// Build the configured embedding provider, tolerating failure (the daemon logs
/// and continues text-only). Returns `None` when no provider could be built.
pub async fn build_provider(config: &GlobalConfig) -> Option<Arc<dyn EmbeddingProvider>> {
    let ecfg =
        config
            .embeddings
            .clone()
            .unwrap_or_else(|| crystalline_core::config::EmbeddingsConfig {
                provider: "local".to_string(),
                model: crystalline_index::embed::DEFAULT_MODEL_ID.to_string(),
                endpoint: None,
                api_key_env: None,
                region: None,
                dimensions: None,
                background_requests_per_minute: None,
                acceleration: Default::default(),
            });
    match provider_from_config(&ecfg).await {
        Ok(p) => Some(Arc::from(p)),
        Err(e) => {
            tracing::warn!("embedding provider unavailable, continuing text-only: {e}");
            None
        }
    }
}

/// Runs embedding passes on demand: one pass per burst of requests, the
/// burst coalesced so queued signals never stack redundant passes. Ends
/// when every sender is gone, which only happens alongside the engine
/// itself going away.
///
/// While background embedding is paused (the provider failed, see
/// `embed_pace`) a request starts no pass: the work stays pending
/// and the worker starts one pass by itself when the pause ends, whether or
/// not anything was written since. That pass's first batch is the probe.
pub async fn run_embed_worker(
    engine: Arc<Engine>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<()>,
) {
    // When the pass the pause holds back is due.
    let mut resume_at: Option<tokio::time::Instant> = None;
    loop {
        match resume_at {
            Some(at) => {
                tokio::select! {
                    got = rx.recv() => {
                        if got.is_none() {
                            return;
                        }
                    }
                    _ = tokio::time::sleep_until(at) => {}
                }
            }
            None => {
                if rx.recv().await.is_none() {
                    return;
                }
            }
        }
        while rx.try_recv().is_ok() {}
        if let Some((left, _)) = engine.embed_paused() {
            resume_at = Some(tokio::time::Instant::now() + left);
            continue;
        }
        resume_at = None;
        match engine.embed_pending_outcome().await {
            Ok(EmbedOutcome::Embedded { chunks, .. }) => {
                if chunks > 0 {
                    // The engine passive-checkpoints on its own past a
                    // hardcoded un-backfilled-frame threshold, so this is disk
                    // reclamation of the post-bulk-embed high-water mark, not
                    // growth control.
                    engine.checkpoint_wal().await;
                }
                // The contradiction pass follows every completed embed pass:
                // a pair is a candidate only once both lead vectors exist, and
                // a status or window edit that embedded nothing can still add
                // or retire one. A pass whose batches were all rejected hands
                // over too, since on an install whose backlog never drains
                // this is the only way in. A domain nothing changed in is
                // skipped by its settled digest, so asking after every pass
                // stays cheap.
                engine.request_contradictions();
            }
            Ok(EmbedOutcome::Paused {
                chunks, retry_in, ..
            }) => {
                if chunks > 0 {
                    engine.checkpoint_wal().await;
                }
                // No contradiction pass: it would embed observation lines
                // through the same provider. The pass after the pause hands
                // over.
                resume_at = Some(tokio::time::Instant::now() + retry_in);
            }
            Ok(EmbedOutcome::AlreadyRunning) => {}
            Err(e) => tracing::warn!("background embed failed: {e}"),
        }
    }
}

// --- free helpers ------------------------------------------------------------

fn parse_mode(s: Option<&str>) -> Result<SearchMode> {
    Ok(match s.unwrap_or("hybrid") {
        "hybrid" => SearchMode::Hybrid,
        "text" => SearchMode::Text,
        "semantic" => SearchMode::Semantic,
        "title" => SearchMode::Title,
        "permalink" => SearchMode::Permalink,
        other => {
            return Err(EngineError::Invalid(format!(
                "unknown search_type '{other}'; expected hybrid, text, semantic, title or permalink"
            )));
        }
    })
}

fn mode_str(m: SearchMode) -> &'static str {
    match m {
        SearchMode::Hybrid => "hybrid",
        SearchMode::Text => "text",
        SearchMode::Semantic => "semantic",
        SearchMode::Title => "title",
        SearchMode::Permalink => "permalink",
    }
}

/// Parse the requested detector families, erroring on an unknown value with the
/// valid set named so a caller recovers in one step.
fn parse_families(requested: &[String]) -> Result<Vec<Family>> {
    let mut out: Vec<Family> = Vec::new();
    for raw in requested {
        let family = Family::parse(raw).ok_or_else(|| {
            let valid: Vec<&str> = Family::ALL.iter().map(|f| f.as_str()).collect();
            EngineError::Invalid(format!(
                "unknown family '{raw}'; valid families: {}",
                valid.join(", ")
            ))
        })?;
        if !out.contains(&family) {
            out.push(family);
        }
    }
    Ok(out)
}

/// Parse the requested finding class, erroring on an unknown value with both
/// valid ones named. `None` and a blank value mean both classes.
fn parse_class(requested: Option<&str>) -> Result<Option<Class>> {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(raw) if raw.eq_ignore_ascii_case("mechanical") => Ok(Some(Class::Mechanical)),
        Some(raw) if raw.eq_ignore_ascii_case("judgment") => Ok(Some(Class::Judgment)),
        Some(raw) => Err(EngineError::Invalid(format!(
            "unknown class '{raw}'; valid classes: mechanical, judgment"
        ))),
    }
}

/// Parse the requested rule ids into their catalog spellings, erroring on an
/// unknown id with the whole catalog named. An id outside the catalog errors
/// here rather than returning silence.
fn parse_rules(requested: &[String]) -> Result<Vec<&'static str>> {
    let mut out: Vec<&'static str> = Vec::new();
    for raw in requested {
        let key = raw.trim().to_ascii_uppercase();
        let info = rule_info(&key).ok_or_else(|| {
            let valid: Vec<&str> = RULES.iter().map(|r| r.id).collect();
            EngineError::Invalid(format!(
                "unknown rule '{raw}'; valid rules: {}",
                valid.join(", ")
            ))
        })?;
        if !out.contains(&info.id) {
            out.push(info.id);
        }
    }
    Ok(out)
}

/// A domain's verify overrides, read from the `.crystalline.yaml` at its root
/// through the loader `crystalline verify` uses, so a file that does not parse
/// means no overrides here as there (validate reports it as `M108`). A virtual
/// domain has no root and therefore no overrides, so its engrams take the
/// default budget.
fn domain_verify_config(source: &ContentSource) -> Option<VerifyConfig> {
    let ContentSource::File { root } = source else {
        return None;
    };
    crystalline_core::verify::load_domain_config(root)
        .config
        .verify
}

/// The approximate token budget for one engram, resolved exactly the way
/// verify's `Q002` resolves it: a per-file override, then the domain default,
/// then [`crystalline_index::sweep::DEFAULT_TOKEN_BUDGET`]. A budget of `0`
/// disables the size rule for that engram. `rel` is the domain-relative,
/// forward-slashed path the override map is keyed by.
fn resolve_token_budget(verify: Option<&VerifyConfig>, rel: &str) -> usize {
    if let Some(v) = verify {
        if let Some(&b) = v.token_budgets.get(rel) {
            return b;
        }
        if let Some(b) = v.token_budget {
            return b;
        }
    }
    crystalline_index::sweep::DEFAULT_TOKEN_BUDGET
}

/// A frontmatter value read as a number, for the `salience` ranking input. An
/// integer, a float and a numeric string all count; anything else is absent, the
/// same neutral reading the index gives a non-numeric salience.
fn yaml_number(value: Option<&YamlValue>) -> Option<f64> {
    match value? {
        YamlValue::Int(i) => Some(*i as f64),
        YamlValue::Float(f) => Some(*f),
        YamlValue::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Why an engine with no instance id walks no file domain of a shared
/// database (see `Engine::walks_no_file_domain`).
/// The key of the heartbeat's own label lookup in the host lock renewal's
/// [`FailureWatch`], beside the domains it renews. No domain is named so.
const LABEL_KEY: &str = "(this instance's label)";

/// The WARN of a host lock this instance lost: `holder` is the instance
/// that holds it now, `instance` this one.
pub(crate) fn log_lost_host_lock(domain: &str, holder: &str, instance: &str) {
    tracing::warn!(
        domain = %domain,
        holder = %holder,
        instance = %instance,
        "lost the host lock for domain '{domain}'; {holder} took it over"
    );
}

pub const REFUSED_ANONYMOUS_WALK: &str = "this process does not sync file domains on a shared database: it has no instance id, so it cannot hold a domain's host lock. Start the daemon (crystalline serve), or run crystalline sync";

/// A host lock a command without a daemon claimed, kept until the process
/// gives it back ([`release_command_locks_everywhere`]).
struct CommandLease {
    store: Arc<StoreLock<dyn Store>>,
    domain: DomainId,
    instance_id: String,
    lease: crystalline_index::HostLease,
}

/// Every host lock a command without a daemon claimed in this process. A
/// give-back is a compare-and-delete on the claim's token, so giving one
/// back twice, or after the command's own walk gave it back, changes
/// nothing.
static COMMAND_LEASES: std::sync::Mutex<Vec<CommandLease>> = std::sync::Mutex::new(Vec::new());

/// Record a host lock as a command's, as a one-shot claim does, for a test
/// of the process end's give-back. Not for production code.
#[doc(hidden)]
pub fn note_command_lock(
    store: Arc<StoreLock<dyn Store>>,
    domain: DomainId,
    instance_id: &str,
    lease: crystalline_index::HostLease,
) {
    COMMAND_LEASES.lock().unwrap().push(CommandLease {
        store,
        domain,
        instance_id: instance_id.to_string(),
        lease,
    });
}

/// How many host locks this process holds for its command, for a test.
#[doc(hidden)]
pub fn command_locks_pending() -> usize {
    COMMAND_LEASES.lock().unwrap().len()
}

/// Give back every host lock a command without a daemon claimed in this
/// process: the CLI calls this when a command ends, on every path it ends
/// by, so a command never leaves a lock it sends no heartbeat for. A lock
/// it took from a live claim of this machine goes back to that claim.
pub async fn release_command_locks_everywhere() {
    let leases: Vec<CommandLease> = std::mem::take(&mut *COMMAND_LEASES.lock().unwrap());
    for held in leases {
        let store = held.store.lock().await;
        if let Err(e) =
            crystalline_index::give_back(&*store, held.domain, &held.instance_id, &held.lease).await
        {
            tracing::debug!("could not give back a command's host lock: {e}");
        }
    }
}

/// What every refusal of a write on an instance that does not host the file
/// domain carries, so each surface can
/// tell it apart (409 over REST).
pub const FILE_HOSTED_MARK: &str = ", the instance that hosts it;";

/// What the refusal of a write into a file domain whose lock nobody holds
/// any more carries (409 over REST, as [`FILE_HOSTED_MARK`]).
pub const FILE_NO_HOST_MARK: &str = " has no host right now;";

/// Why a write into a file domain is refused when nobody holds its lock
/// any more (its holder released it while the write waited).
pub(crate) fn file_no_host_refusal(name: &str) -> EngineError {
    EngineError::Conflict(format!("domain '{name}'{FILE_NO_HOST_MARK} try again"))
}

/// Why a write into a file domain is refused on an instance that does not
/// host it: names the host and the two ways on.
pub(crate) fn file_host_refusal(name: &str, label: &str) -> EngineError {
    EngineError::Conflict(format!(
        "domain '{name}' is written by {label}{FILE_HOSTED_MARK} write there, or move the domain here with crystalline sync --domain {name} --take-over"
    ))
}

/// Why a walk of a file domain another live instance hosts is refused or
/// left out: names the host by its label and its last heartbeat, and the two
/// ways on, a take-over with the one command that takes `--take-over` for a
/// domain, or the same work on the host.
fn host_refusal(name: &str, host: &DomainHost) -> String {
    format!(
        "domain '{name}' is hosted by {} (last heartbeat {}); run crystalline sync --domain {name} --take-over, or run this on the host",
        host.label, host.heartbeat_at
    )
}

/// What presenting a draft share-link did.
///
/// Two answers rather than an answer and an error, because binding the link and
/// joining the draft are two steps and only the first of them decides whether
/// the caller may SEE the draft. A reader who may not edit it, and one already
/// working in as many drafts as this instance keeps open for one account, have
/// each redeemed the link and may read what it opens; a read that failed on
/// either would be answering a question nobody asked. Every way the link itself
/// fails to open anything stays an error, because that caller has to be told.
pub enum OpenedLink {
    /// The link bound and this holder is inside the draft.
    Joined {
        /// The key this holder presents the join with.
        key: String,
        /// The join itself, which is what routes a write.
        join: crate::join::Join,
    },
    /// The link bound and the draft is readable; the join was refused, and the
    /// sentence says why. A write is refused with it; a read is not.
    ReadOnly(String),
}

/// The document a wholesale capture would replace, when somebody has it open.
///
/// Both fields are what the question needs and neither is the caller's to
/// derive: the permalink is where the title would land, and `present` is who
/// is in the room with the agent asking - its own slot left out, the way every
/// other answer about a room leaves it out.
pub struct LiveWriteTarget {
    /// The permalink the capture resolved to, so the question names the engram
    /// rather than the title typed at it.
    pub permalink: String,
    /// Who is in the room over it right now, in the order the room reports.
    pub present: Vec<String>,
}

/// What one source edit did: the mirror warning it may owe, and - when a
/// co-editing room was open over the engram - the live document it landed in
/// instead of the file or the row.
///
/// Two fields rather than one return value each, because both travel to the
/// same place: the receipt the caller builds. `live` is `None` for nearly
/// every edit there is, which is the ordinary write path saying it wrote
/// ordinarily.
struct SourceEdited {
    /// The unmirrored-draft warning, when the write owed one.
    warning: Option<String>,
    /// The live document this edit composed into, when one was open.
    live: Option<crate::collab::session::LiveApplied>,
    /// How many domain spellings the final text had rewritten to their
    /// canonical name, `0` when none were.
    normalized: usize,
    /// Whether the edit was found to change nothing and so wrote nothing:
    /// no file, no row, no draft, no live compose and no generated stamp.
    /// Only an edit that asked for the check (`skip_unchanged`) reports it.
    unchanged: bool,
    /// Whether a room was open over the document and did not take the edit
    /// (it would not save it, or kept moving under it), so the edit was
    /// written to the source behind it instead.
    room_passed: bool,
}

/// A source edit that failed, and whether the source may already carry the new
/// bytes when it did.
///
/// The flag is the whole point of the type. [`Engine::split_engram_as`] writes a
/// second engram before it edits the source, and it may only take that engram
/// back while the source is provably as it was; once the source has been
/// rewritten, deleting the new engram is what would lose the moved
/// observations, since the source no longer holds them.
struct SourceEditFailure {
    /// Whether the source's stored bytes may already be the edited ones.
    wrote: bool,
    /// The failure itself, reported to the caller unchanged.
    error: EngineError,
}

impl SourceEditFailure {
    /// A failure with the source still as it was: the read, the checksum
    /// compare, the edit itself, the temporal enforcement or a refused write.
    fn before(error: EngineError) -> SourceEditFailure {
        SourceEditFailure {
            wrote: false,
            error,
        }
    }

    /// A failure with the source's bytes already replaced, or possibly
    /// replaced: the reindex that follows a file write, and any failure of the
    /// virtual store call that both swaps and indexes.
    fn after(error: EngineError) -> SourceEditFailure {
        SourceEditFailure { wrote: true, error }
    }
}

/// What a split resolved to: the text leaving the source, the text staying and
/// how much of each kind of thing moved.
struct SplitPlan {
    /// The selected lines, in source order, with surrounding blank lines
    /// trimmed off.
    moved: String,
    /// The source with those lines gone, frontmatter and all.
    remaining: String,
    /// How many distinct observation bullets moved. A bullet that also sits
    /// inside a moved section is counted here as well, since the caller named
    /// it both ways.
    observations: usize,
    /// How many distinct sections moved: line ranges rather than paths, so two
    /// spellings of one heading count once. A path naming a subsection of
    /// another moved section is a different range and counts separately, which
    /// is the honest answer to "how many sections did you name that moved".
    sections: usize,
}

fn section_err(e: crystalline_core::emit::EditError) -> EngineError {
    match e {
        crystalline_core::emit::EditError::SectionNotFound { path, headings } => {
            let mut message = format!("no section found for heading path: {path}");
            if !headings.is_empty() {
                let shown: Vec<&str> = headings.iter().take(30).map(String::as_str).collect();
                message.push_str(&format!(
                    ". Headings in the document: {}",
                    shown.join(" | ")
                ));
                if headings.len() > shown.len() {
                    message.push_str(&format!(" (and {} more)", headings.len() - shown.len()));
                }
            }
            EngineError::NotFound(message)
        }
    }
}

/// How recording an `old -> new` tag alias in a MANIFEST source resolves, once
/// per affected domain. Both the file and virtual recording branches route
/// through [`decide_alias_record`] so they can never diverge on the decision.
enum AliasRecord {
    /// The source gained the mapping; write this edited text back.
    Recorded(String),
    /// The exact folded pair was already declared, so nothing is written but the
    /// mapping is in effect and the domain still counts as recorded.
    AlreadyPresent,
    /// `old` is already aliased to a different canonical, which first-wins
    /// parsing keeps, so an appended bullet would be inert: nothing is written
    /// and the domain is surfaced as a conflict rather than a false success.
    Conflict,
}

/// Decide how recording `old_f -> new_f` in a MANIFEST `source` should be
/// handled, touching no store. `old_f` and `new_f` are already folded. A `Some`
/// append that first-wins parsing would not honor (a different mapping for
/// `old_f` already wins) is reported as a [`AliasRecord::Conflict`].
fn decide_alias_record(source: &str, old_f: &str, new_f: &str) -> AliasRecord {
    match crystalline_core::append_tag_alias(source, old_f, new_f) {
        None => AliasRecord::AlreadyPresent,
        Some(edited) => {
            let effective = crystalline_core::tag_alias_pairs(&edited)
                .into_iter()
                .any(|(alias, canonical)| alias == old_f && canonical == new_f);
            if effective {
                AliasRecord::Recorded(edited)
            } else {
                AliasRecord::Conflict
            }
        }
    }
}

/// A file domain's lock and routing bullets from one read and one parse of
/// its MANIFEST: the lock [`Engine::domain_is_read_only`] reads
/// (`crystalline_core::read_only_at`) and the bullets a listing with routing
/// shows. Unlocked with no bullets when the MANIFEST is missing, unreadable
/// or does not parse, the answer each of the two reads gives on its own.
fn manifest_lock_and_bullets(root: &Path) -> (bool, Vec<String>) {
    let Ok(source) = std::fs::read_to_string(root.join("MANIFEST.md")) else {
        return (false, Vec::new());
    };
    let Ok(engram) = parse_engram(&source) else {
        return (false, Vec::new());
    };
    let manifest = Manifest::from_engram(&engram, &source);
    (
        manifest.read_only().is_on(),
        manifest.routing_bullets().to_vec(),
    )
}

fn read_engram_file(root: &Path, rel: &str) -> Option<Engram> {
    let abs = join_rel(root, rel);
    let source = std::fs::read_to_string(abs).ok()?;
    parse_engram(&source).ok()
}

/// How many entries [`WriteLocks`] holds before its first prune.
const WRITE_LOCKS_PRUNE_AT: usize = 256;

/// The per-file write locks, keyed by [`lock_key`], with what keeps the map
/// from growing with every file a long-lived process ever wrote.
///
/// **An entry nobody holds is pruned.** A holder and a waiter each keep a
/// clone of the entry's `Arc` (taking the mutex needs one), and a clone is
/// only ever made under the map's own guard, which the prune holds too. So an
/// entry whose `Arc` is held by the map alone is one nobody holds, nobody waits
/// on and nobody can reach before the guard is released: dropping it changes
/// nothing, and the next writer of that file gets a fresh mutex no one else has.
///
/// The prune runs when the map reaches `prune_at`, which then moves to twice
/// what is left (never below [`WRITE_LOCKS_PRUNE_AT`]), so a burst of held
/// locks costs one walk per doubling rather than one per lookup.
#[derive(Debug)]
pub(super) struct WriteLocks {
    map: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    prune_at: usize,
}

impl Default for WriteLocks {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            prune_at: WRITE_LOCKS_PRUNE_AT,
        }
    }
}

impl WriteLocks {
    /// The lock for `key`, created when there is none.
    fn get(&mut self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let lock = match self.map.get(key) {
            Some(lock) => lock.clone(),
            None => {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                self.map.insert(key.to_string(), lock.clone());
                lock
            }
        };
        if self.map.len() >= self.prune_at {
            // The lock just handed out has a second `Arc` now, so it stays.
            self.map.retain(|_, lock| Arc::strong_count(lock) > 1);
            self.prune_at = (self.map.len() * 2).max(WRITE_LOCKS_PRUNE_AT);
        }
        lock
    }

    /// How many entries the map holds.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

/// The [`Engine::write_locks`] key for a file: its canonical path wherever the
/// filesystem can resolve one, so two spellings of one file - a symlinked
/// domain root, a `..` segment, a case difference the filesystem folds - share
/// a lock instead of each getting their own.
///
/// **One key from before the folder exists to after the file does.** A file
/// not created yet is spelled as its nearest existing ancestor, canonicalized,
/// with the rest appended ([`crate::rename::canonical_path`]). The key must not
/// change while a create runs: the first writer makes the missing folders while
/// it holds the lock, so a second writer asks for the lock in that moment, and
/// a different key would hand it a mutex of its own. Both would then find the
/// path free and both would write. A relative path is made absolute first, so
/// it does not change once it can be resolved.
///
/// What stays as spelled is the part that does not exist yet: on a filesystem
/// that folds case, `assets/a.png` and `assets/A.png` have two keys until one
/// of them is created.
fn lock_key(abs: &Path) -> String {
    let absolute = std::path::absolute(abs);
    crate::rename::canonical_path(absolute.as_deref().unwrap_or(abs))
        .to_string_lossy()
        .into_owned()
}

/// A registered file domain's root, canonicalized. Falls back to the expanded
/// (non-canonical) path when it no longer resolves, so a domain whose folder
/// moved away still compares by its last-known path instead of silently
/// dropping out of the comparison. A virtual domain has no path, so `None`.
fn canonicalized_file_path(entry: &DomainEntry) -> Option<PathBuf> {
    crystalline_core::config::registration::canonical_root(entry)
}

/// The name of the file domain already rooted at `canonical`, if any: the
/// idempotency hook so re-creating the same folder adopts its existing
/// registration rather than adding a second domain over the same files.
fn existing_file_domain_at<'a>(canonical: &Path, cfg: &'a GlobalConfig) -> Option<&'a str> {
    cfg.domains.iter().find_map(|(name, entry)| {
        (canonicalized_file_path(entry).as_deref() == Some(canonical)).then_some(name.as_str())
    })
}

/// Whether `name` is registered to a path other than `canonical`. A virtual
/// domain already using `name` counts as taken, since it has no path to
/// compare. Drives [`unique_domain_name`]'s collision search.
fn name_taken_by_other(name: &str, canonical: &Path, cfg: &GlobalConfig) -> bool {
    // A name that folds onto another domain's local name is taken too: the
    // two would share one state folder on a disk that ignores case.
    if case_twin(name, None, cfg.domains.iter()).is_some() {
        return true;
    }
    match cfg.domains.get(name) {
        None => false,
        Some(entry) => canonicalized_file_path(entry).as_deref() != Some(canonical),
    }
}

/// What a connect without a branch answers when the forge could not say which
/// branch is the repository's default. An error about the connection itself
/// (expired, missing, or blocked by an organization) passes through
/// unchanged, since naming a branch fixes none of them and its own message
/// names the fix; every other failure is refused with the way around it.
/// Never a fall back to `main`.
fn default_branch_refusal(repo: &str, e: RemoteError) -> EngineError {
    match e {
        RemoteError::AuthExpired { .. }
        | RemoteError::NotConnected
        | RemoteError::SsoAuthorizationRequired { .. }
        | RemoteError::OauthAppRestricted { .. }
        // A credential problem, which naming a branch would not fix: the App
        // is not installed on the repository, or cannot be used at all.
        | RemoteError::AppNotInstalled { .. }
        | RemoteError::AppCredential(_) => e.into(),
        other => RemoteError::Refused(format!(
            "could not read the default branch of {repo} ({other}), so nothing was added; \
             name the branch to track (--branch on the command line, branch in add_domain \
             and in the JSON API) and try again"
        ))
        .into(),
    }
}

/// Derive a domain name from a folder's basename using the same slug rules as a
/// permalink, falling back to `domain` for a basename that slugifies to nothing
/// (a root path, or one made only of punctuation). Appends `-2`, `-3`... when
/// the name is already registered to a different path, so a derived name never
/// silently collides with an unrelated domain, and the name always passes
/// `validate_domain_name` (a folder called `CON` becomes `con-2`).
fn unique_domain_name(canonical: &Path, cfg: &GlobalConfig) -> String {
    let basename = canonical
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| canonical.display().to_string());
    crystalline_core::config::registration::derive_domain_name(&basename, |candidate| {
        name_taken_by_other(candidate, canonical, cfg)
    })
}

/// Every file under `root` as `(forward-slashed relative path, absolute
/// path, class)`, sorted by path, so a caller keeps what its own policy
/// keeps. Hidden folders are not entered, except inside a Reflection the
/// layout keeps in effect (its baseline lives in `.reflected/`). Mirrors the
/// sync engine's walk so `domain import` and the export see the same files a
/// file-domain sync would.
fn walk_classified(root: &Path, layout: &DomainLayout) -> Vec<(String, PathBuf, PathClass)> {
    let mut out = Vec::new();
    let walker = walkdir::WalkDir::new(root).into_iter().filter_entry(|e| {
        e.depth() == 0 || layout.classify(&slash_rel(root, e.path())) != PathClass::Hidden
    });
    for entry in walker.filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = slash_rel(root, entry.path());
        let class = layout.classify(&rel);
        out.push((rel, entry.path().to_path_buf(), class));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Whether a directory exists and contains at least one entry.
fn dir_is_nonempty(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut it| it.next().is_some())
        .unwrap_or(false)
}

/// Whether a sync or reindex pass moved anything on disk, the gate on
/// regenerating the domain's index files. A pass that classified every file as
/// unchanged leaves the listing exactly as it is, so it must not pay for a
/// second walk of the domain.
fn changed_anything(report: &SyncReport) -> bool {
    report.added > 0 || report.updated > 0 || report.deleted > 0 || report.moved > 0
}

/// The paths a sync's refresh of the generated index files reads again
/// whatever their stat says: every path the apply changed (both ends of a
/// move) and every file that failed, so a file that turned unparseable is
/// listed by its stem at once.
fn touched_by(report: &SyncReport) -> crate::index_files::Touched {
    let mut paths = Vec::with_capacity(report.changes.len() + report.failed.len());
    for change in &report.changes {
        paths.push(change.path.clone());
        if let Some(from) = &change.from {
            paths.push(from.clone());
        }
    }
    paths.extend(report.failed.iter().map(|(path, _)| path.clone()));
    crate::index_files::Touched::Paths(paths)
}

/// A captured audience on the change bus, released when dropped, so a
/// rename or removal that stops half way never leaves a name captured.
pub(crate) struct AudienceHold<'a> {
    bus: &'a crate::changes::ChangeBus,
    name: String,
}

impl Drop for AudienceHold<'_> {
    fn drop(&mut self) {
        self.bus.release(&self.name);
    }
}

/// The label a share actor's own changes are announced under: the account,
/// or nobody for the machine owner and an unauthenticated HTTP agent, the
/// rule `crate::changes::change_label` applies to a scope.
fn share_actor_label(actor: &ShareActor) -> Option<String> {
    match actor {
        ShareActor::Account(name) | ShareActor::Agent(name) => Some(name.clone()),
        ShareActor::Owner | ShareActor::HttpAgent | ShareActor::Machine => None,
    }
}

/// The refusal for a path whose filename is one of the OKF reserved names.
/// Actionable: it says which name is reserved, why, and what to do instead.
fn reserved_name_error(rel: &str) -> String {
    format!(
        "'{rel}' would use the reserved filename {} or {}: OKF keeps both for the generated directory index and log, so they are never engrams. Choose another title or destination filename.",
        crystalline_core::INDEX_FILE,
        crystalline_core::LOG_FILE
    )
}

/// Join a forward-slashed domain-relative path onto a root, per-segment so it is
/// correct on every platform.
pub(crate) fn join_rel(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        p.push(seg);
    }
    p
}

/// Whether a domain-relative path stays inside the domain: no empty, `.` or
/// `..` segment, and not absolute. [`join_rel`] pushes what it is given segment
/// by segment and would happily push a `..`, so every destination is screened
/// here before any path is built.
///
/// This is the containment rule alone. It deliberately says nothing about the
/// characters a segment may hold, because an engram file is whatever a person
/// named it: the sync walk indexes `notes/plan: v2.md` like any other markdown
/// file, so a save, a move or a restore addressing that engram has to keep
/// working. [`is_contained_rel`] adds the character rules on top, for the paths
/// that arrive from outside.
pub(crate) fn is_within_domain(rel: &str) -> bool {
    !rel.is_empty()
        && !Path::new(rel).is_absolute()
        && rel
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// [`is_within_domain`] plus the character rules for untrusted input: an
/// archive entry and an attachment path, neither of which a person typed as a
/// filename here. A backslash or a colon inside a segment is refused because
/// both are separators or drive and stream markers on Windows, where a name
/// that looks contained on one platform escapes on another.
pub(crate) fn is_contained_rel(rel: &str) -> bool {
    is_within_domain(rel) && rel.split('/').all(|seg| !seg.contains(['\\', ':']))
}

/// A domain-relative folder as the store's path prefix: the trailing slash is
/// what makes the match a folder rather than a string, so `notes` selects
/// `notes/deep/y.md` and never the sibling `notes-misc/z.md`.
///
/// The root - an empty value, `/` or `./` - is `None`, meaning the whole
/// domain. Written once and shared by the tree and the folder-scoped listing,
/// so the two can never disagree about what a folder is.
fn folder_prefix(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start_matches("./").trim_matches('/');
    (!trimmed.is_empty()).then(|| format!("{trimmed}/"))
}

/// Normalize a destination into a forward-slashed `.md` path. A `.` segment is
/// dropped with the empty ones (it resolves to nothing); a `..` segment
/// survives, so the containment screen at the call site refuses it rather than
/// this quietly resolving a destination nobody asked for.
fn normalize_md(dest: &str) -> String {
    let trimmed = dest.trim_start_matches("./").trim_matches('/');
    let joined = trimmed
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        String::new()
    } else if joined.to_lowercase().ends_with(".md") {
        joined
    } else {
        format!("{joined}.md")
    }
}

/// The one line a write path answers with when the file it would rewrite is
/// not UTF-8 text: nothing is written, and the person is told how to fix it.
pub(crate) fn not_utf8_message(abs: &Path) -> String {
    format!(
        "{} is not valid UTF-8, so it cannot be read or written as text; save it as UTF-8 and try again",
        abs.display()
    )
}

/// An io error from reading a text file, with the not-UTF-8 case said in the
/// words [`not_utf8_message`] uses rather than as a bare io error.
pub(crate) fn text_read_error(abs: &Path, source: std::io::Error) -> EngineError {
    if source.kind() == std::io::ErrorKind::InvalidData {
        return EngineError::Invalid(not_utf8_message(abs));
    }
    EngineError::Io {
        path: abs.display().to_string(),
        source,
    }
}

/// The error of a write to `tmp`, the temporary file beside `abs`. It names
/// `abs`, the file the caller asked for: the temporary name is new at every
/// try, so it would tell the reader nothing and make each repeat of one
/// failure look like another one. The log keeps the temporary name.
fn temp_io_error(abs: &Path, tmp: &Path, source: std::io::Error) -> EngineError {
    tracing::debug!(
        path = %abs.display(),
        temp = %tmp.display(),
        error = %source,
        "writing the temporary file failed"
    );
    EngineError::Io {
        path: abs.display().to_string(),
        source,
    }
}

/// Write an engram, a MANIFEST or any other domain text file: always as UTF-8
/// with LF line endings, the whole file, whatever the text it was given held.
/// Attachments, whose bytes are never text to convert, go through
/// [`write_bytes`] instead.
fn write_file(abs: &Path, contents: &str) -> Result<()> {
    write_bytes(abs, crystalline_core::to_lf(contents).as_bytes())
}

/// [`write_file`], with the file's modified time set to `modified` before
/// it takes the file's place, so nothing that watches the folder sees the
/// new text with another time.
fn write_file_keeping_modified(
    abs: &Path,
    contents: &str,
    modified: std::time::SystemTime,
) -> Result<()> {
    let tmp = crystalline_core::path::hidden_temp_path(abs, "tmp");
    let file = std::fs::File::create(&tmp).map_err(|source| temp_io_error(abs, &tmp, source))?;
    let written =
        std::io::Write::write_all(&mut &file, crystalline_core::to_lf(contents).as_bytes())
            .and_then(|()| file.set_modified(modified));
    drop(file);
    if let Err(source) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(temp_io_error(abs, &tmp, source));
    }
    std::fs::rename(&tmp, abs).map_err(|source| EngineError::Io {
        path: abs.display().to_string(),
        source,
    })?;
    Ok(())
}

fn write_bytes(abs: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent).map_err(|source| EngineError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    // Write to a sibling temp then rename so the watcher never sees a partial
    // file. The name is hidden, so a crash between the write and the rename
    // leaves nothing a sync or a share picks up, and its counter keeps two
    // writes to one file inside one process apart: the pid alone would give
    // both the same temp path and they would interleave their bytes there.
    let tmp = crystalline_core::path::hidden_temp_path(abs, "tmp");
    std::fs::write(&tmp, contents).map_err(|source| temp_io_error(abs, &tmp, source))?;
    std::fs::rename(&tmp, abs).map_err(|source| EngineError::Io {
        path: abs.display().to_string(),
        source,
    })?;
    Ok(())
}

/// Screen an attachment path before it reaches a filesystem or the store:
/// [`crystalline_core::validate_asset_path`]'s rules - the reserved prefix, the
/// segment rules, the character rules, the length ceiling and the extension
/// allowlist - reported as a malformed request.
pub(crate) fn validate_attachment_path(path: &str) -> Result<()> {
    crystalline_core::validate_asset_path(path)
        .map_err(|e| EngineError::Invalid(format!("attachment path '{path}': {e}")))
}

/// The absolute path an attachment occupies under a file domain's root, proven
/// to stay inside it.
///
/// Two proofs, because they catch different things.
/// [`is_contained_rel`] refuses a relative path that could climb out
/// (`..`, an absolute path, a Windows separator or drive marker) before any
/// path is built, which is the one that matters for untrusted input.
/// Canonicalization then catches what a string check cannot see: an `assets`
/// folder, or a folder inside it, that is a symlink pointing somewhere else
/// entirely. It is taken on the deepest ancestor that actually exists, since
/// the file itself usually does not yet.
fn contained_asset_path(root: &Path, rel: &str) -> Result<PathBuf> {
    if !is_contained_rel(rel) {
        return Err(EngineError::Invalid(format!(
            "attachment path '{rel}' escapes the domain root"
        )));
    }
    let abs = join_rel(root, rel);
    // A root that cannot be resolved does not exist yet, so there is no
    // symlink in place to escape through and the segment-by-segment join
    // stands on its own.
    let Ok(canonical_root) = std::fs::canonicalize(root) else {
        return Ok(abs);
    };
    let mut probe = abs.clone();
    while probe != *root {
        if let Ok(resolved) = std::fs::canonicalize(&probe) {
            if !resolved.starts_with(&canonical_root) {
                return Err(EngineError::Invalid(format!(
                    "attachment path '{rel}' resolves outside the domain root"
                )));
            }
            break;
        }
        match probe.parent() {
            Some(parent) => probe = parent.to_path_buf(),
            None => break,
        }
    }
    Ok(abs)
}

/// What an attachment write landed as: the row that now describes it, and
/// whether it is this actor's own draft rather than the domain's file.
///
/// `draft` is the whole of what review mode adds to an upload, so it rides out
/// on the receipt rather than being inferred from the domain's configuration by
/// whoever renders it.
#[derive(Debug, Clone)]
pub struct WrittenAttachment {
    /// The row describing the bytes as stored.
    pub row: AttachmentRow,
    /// Whether the bytes landed in the writer's own files overlay rather than
    /// in the folder the team reviewed.
    pub draft: bool,
    /// Whether the path showed no file before, as the writer sees the
    /// domain: in an overlay, neither its own bytes nor a reviewed file it
    /// has not deleted.
    pub created: bool,
    /// Whether the path already showed exactly these bytes, so nothing was
    /// written: a retry of an upload that already landed.
    pub unchanged: bool,
}

/// The metadata row describing these bytes at this path. The mime comes from
/// the extension and never from a caller, which is why this cannot be built
/// before [`validate_attachment_path`] has accepted the path.
pub(crate) fn attachment_row(path: &str, bytes: &[u8], modified: String) -> Result<AttachmentRow> {
    let mime = crystalline_core::asset_mime(path).ok_or_else(|| {
        EngineError::Invalid(format!(
            "attachment path '{path}': an attachment must carry an allowlisted file extension"
        ))
    })?;
    Ok(AttachmentRow {
        path: path.to_string(),
        sha256: sha256_hex(bytes),
        mime: mime.to_string(),
        size: bytes.len() as u64,
        modified,
    })
}

/// One engram whose references a move rewrites, found by
/// [`Engine::move_linkers`] and rewritten by [`Engine::relink_engram`].
#[derive(Debug)]
struct MoveLinker {
    /// Its domain's name.
    domain: String,
    /// Its domain's id.
    domain_id: DomainId,
    /// Its domain-relative path.
    path: String,
}

/// What a cross-domain move does with the folder of the skill engram it
/// moves ([`Engine::skill_files_to_carry`]).
#[derive(Debug)]
enum SkillCarry {
    /// The folder is the engram's: these files travel, each at its path.
    Folder(Vec<String>),
    /// The folder `assets/skills/<folder>/` is not the engram's, so none of
    /// its files travel, not even linked ones; `warning` says why.
    Kept { folder: String, warning: String },
}

/// One attachment a cross-domain move takes along with its engram. Built by
/// [`Engine::plan_attachment_carry`] and acted on by
/// [`Engine::carry_attachments`].
#[derive(Debug)]
struct AttachmentCarry {
    /// The path it has in the source domain.
    from: String,
    /// The path it takes at the destination: the same one, unless something
    /// different already sits there.
    to: String,
    /// Whether the destination already holds exactly these bytes under `to`,
    /// so there is nothing to write there.
    reuse: bool,
    /// Whether another engram in the source domain still references or claims
    /// it, so the source copy stays behind.
    shared: bool,
}

/// The receipt sentence for an attachment the source domain does not hold, so
/// the move takes nothing along for the reference that names it.
///
/// The wire text lives here alone: the trace line the planner also writes
/// formats this same sentence and adds the store error beside it, which is an
/// operator's detail rather than something a caller's receipt should carry.
fn attachment_missing_warning(path: &str, permalink: &str, domain: &str) -> String {
    format!(
        "attachment '{path}' referenced by '{permalink}' is not in '{domain}'; the move carries nothing for it"
    )
}

/// The receipt sentence for an attachment that stays in the source domain
/// because no free name for it could be settled at the destination.
fn attachment_not_carried_warning(path: &str, dest_domain: &str) -> String {
    format!(
        "attachment '{path}' could not be carried to '{dest_domain}'; its reference at the destination may resolve to a different same-name file"
    )
}

/// The counting's verdict, resolved so that not knowing can only point the
/// safe way.
///
/// A failure to count means "we do not know whether anything else in the
/// domain still uses these files", and the only reading of not knowing that
/// cannot destroy something is that something does: an unknown resolves to
/// shared, which copies the attachment and leaves the source copy where it is.
/// The opposite default would let a store hiccup authorize a delete, and a
/// delete is the one step of a move that cannot be taken back.
fn resolve_shared(counted: Result<HashSet<String>>, candidates: &[String]) -> HashSet<String> {
    match counted {
        Ok(shared) => shared,
        Err(e) => {
            tracing::warn!(
                "the referents of the attachments being moved could not be counted ({e}); each one is copied rather than moved, so nothing is removed from the source"
            );
            candidates.iter().cloned().collect()
        }
    }
}

/// The address a write's receipt names, resolved so that decorating a receipt
/// can never fail the write it describes.
///
/// Every caller asks the index for the permalink of something it has just
/// written, after the write and its reindex are committed. That read-back is
/// worth doing (the index takes an engram's permalink from its frontmatter, so
/// an author or a rename may have moved the address), but it is the last step
/// of an operation that is already done: a store error here would report a
/// committed write as failed and invite a caller to retry something that
/// already happened. So a failure is logged at debug and answered the same way
/// a missing row is, with the name the caller went in with.
fn receipt_permalink(found: Result<Option<String>>, fallback: String) -> String {
    match found {
        Ok(Some(permalink)) => permalink,
        Ok(None) => fallback,
        Err(e) => {
            tracing::debug!(
                "the address of the engram just written could not be read back ({e}); the receipt names '{fallback}', the address it went in with"
            );
            fallback
        }
    }
}

/// Every attachment one engram's own text points at: the `assets/` references
/// in its body plus the one an `analyzes` claim in its frontmatter names,
/// deduplicated and in reference order.
///
/// The one enumeration of "what does this engram use", which the cross-domain
/// move uses to carry them. Text that will not parse is read as a body on its
/// own rather than dropped, because a reference in unparseable text is still a
/// reference.
fn referenced_asset_paths(content: &str) -> Vec<String> {
    let parsed = parse_engram(content).ok();
    let body = parsed
        .as_ref()
        .map_or(content, |engram| engram.body.as_str());
    let mut paths = crystalline_core::find_asset_refs(body);
    if let Some(claim) = parsed.as_ref().and_then(|e| asset_claim(&e.frontmatter))
        && !paths.contains(&claim)
    {
        paths.push(claim);
    }
    paths
}

/// The part of an attachment path below the reserved folder (`notes/shot.png`
/// for `assets/notes/shot.png`), which is the part every spelling of a
/// reference to it shares.
fn asset_tail(path: &str) -> &str {
    path.strip_prefix(crystalline_core::ASSETS_PREFIX)
        .unwrap_or(path)
}

/// One domain's sweep: its report and how many of its engrams no longer parse.
struct DomainSweep {
    /// The ranked findings for that domain, acknowledgments already applied.
    report: SweepReport,
    /// Engrams that failed to parse and were skipped rather than failing the
    /// run.
    unparsed: usize,
}

/// What an `evolve_ack` assignment asks for, read out of its value and nothing
/// else. [`Engine::ack_intent`] is how a surface gets one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AckIntent {
    /// Record `rule`'s finding as intentional, with the caller's note.
    Record {
        /// The rule id, uppercased.
        rule: String,
        /// Why the finding is intentional, folded to one line.
        note: Option<String>,
    },
    /// Take `rule`'s acknowledgment back, so the finding resurfaces.
    Remove {
        /// The rule id, uppercased.
        rule: String,
    },
}

/// What [`Engine::unacknowledge_finding_as`] took back, and what it had to
/// leave. Nothing in either list is a withdrawal of an entry that was not
/// there, which the REST surface answers as a 404.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Withdrawal {
    /// The permalinks whose entries went: the named engram first when it held
    /// one, then for `V112` every other engram of the pair's two folders.
    pub removed_from: Vec<String>,
    /// The permalinks still holding an entry for the named pair, each with
    /// the reason it could not be taken back (a draft shared to read and not
    /// joined, or a rewrite that failed). Only `V112` reaches past the engram,
    /// so only a `V112` withdrawal ever fills it.
    pub not_removed_from: Vec<(String, String)>,
}

impl Withdrawal {
    /// Whether any entry went.
    pub fn removed(&self) -> bool {
        !self.removed_from.is_empty()
    }
}

/// An [`AckIntent`] the server has completed, on its way to the text edit: the
/// record carries the scope only a sweep could supply, the removal carries the
/// rule alone because the entry it names is already in the file.
enum AckDraft {
    Record(EvolveAck),
    Remove(String),
}

/// Split an `evolve_ack` value into what it asks for: a record, or a removal.
///
/// The record form is the rule id up to the first whitespace and everything
/// after it as the note. The id is uppercased, so `v101 keep` records the same
/// acknowledgment `V101 keep` does.
///
/// The removal form is the whole first token being exactly `remove`, followed
/// by one rule id and nothing else. Case-sensitive and whole-token on purpose:
/// the record form puts the rule first, so `V101 remove this later` is a note
/// that happens to start with the word and stays a record. Trailing text is
/// refused rather than dropped, because the most likely thing after the rule is
/// a note the caller believed was being stored.
fn parse_ack_value(raw: &str) -> Result<AckIntent> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(EngineError::Invalid(ack_value_message()));
    }
    let (head, rest) = match raw.split_once(char::is_whitespace) {
        Some((head, rest)) => (head, rest.trim()),
        None => (raw, ""),
    };
    if head == REMOVE_VERB {
        let mut tokens = rest.split_whitespace();
        let Some(rule) = tokens.next() else {
            return Err(EngineError::Invalid(removal_form_message(
                "name the rule to take back",
            )));
        };
        if tokens.next().is_some() {
            return Err(EngineError::Invalid(removal_form_message(
                "drop the extra text",
            )));
        }
        let rule = rule.to_ascii_uppercase();
        if rule_info(&rule).is_none() {
            return Err(EngineError::Invalid(unknown_rule_message(&rule)));
        }
        return Ok(AckIntent::Remove { rule });
    }
    let rule = head.trim().to_ascii_uppercase();
    if rule_info(&rule).is_none() {
        return Err(EngineError::Invalid(unknown_rule_message(&rule)));
    }
    let note = fold_note(rest);
    Ok(AckIntent::Record {
        rule,
        note: (!note.is_empty()).then_some(note),
    })
}

/// The first token that makes an `evolve_ack` value a removal.
const REMOVE_VERB: &str = "remove";

/// The last stop before an `evolve_ack` rewrite is persisted: the bytes have to
/// parse, or nothing is written and the caller hears why.
///
/// Both halves of the key run through it, because neither edits lines in place:
/// a record and a removal each re-render the whole value from the entries that
/// survive ([`set_evolve_ack`]), so what lands is emitter output rather than the
/// file minus a line. A write that persisted unparseable bytes would make the
/// engram invisible to the sweep, to `read_engram` and to search - the one
/// failure this path must never cause while claiming to tidy knowledge up.
/// `act` names which half refused, so a caller reads what did not happen rather
/// than a generic parse complaint.
fn guarded_ack_write(out: String, act: &str, identifier: &str) -> Result<String> {
    parse_engram(&out).map_err(|e| {
        EngineError::Invalid(format!(
            "the {act} would leave '{identifier}' unparseable ({e}); nothing was written"
        ))
    })?;
    Ok(out)
}

/// What a caller hears when an `evolve_ack` assignment carries no value at all.
///
/// It names **both** forms rather than only the record, because this is the
/// message an agent that guessed at the key reads, and the take-back has no
/// other discovery path: nothing in a value it typed wrong hints that `remove
/// <rule-id>` exists. An error text is a teaching surface here, so the cost of
/// the second clause is a line and the benefit is the other half of the verb.
fn ack_value_message() -> String {
    format!(
        "{EVOLVE_ACK_KEY} takes a rule id optionally followed by a note ('V101 lineage citation, keep'), or 'remove <rule-id>' to take an acknowledgment back"
    )
}

/// What a caller hears when the removal form is malformed: the form itself,
/// then the fix.
fn removal_form_message(fix: &str) -> String {
    format!("a removal takes exactly 'remove <rule-id>'; {fix}")
}

/// A note as one line of prose: every run of whitespace, newlines included,
/// folded to a single space.
///
/// Folded rather than refused, deliberately. A note is free text a person pastes
/// into a box - a two-line justification out of a chat window is the ordinary
/// case, not an attack - and refusing it would send them back to reformat prose
/// that nothing ever parses. It is also never machine-read: it is shown back to
/// whoever reads the queue, and one line reads the same as two there.
///
/// What the folding buys is that the frontmatter this lands in stays valid. The
/// emitter escapes control characters too (`crystalline_core::emit`), so this is
/// the readable half of a defense that holds at both ends rather than the only
/// guard.
fn fold_note(note: &str) -> String {
    note.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What a caller hears when it names a rule the catalog does not have.
fn unknown_rule_message(rule: &str) -> String {
    format!(
        "'{rule}' is not a rule the sweep knows; the catalog holds {}",
        RULES.iter().map(|r| r.id).collect::<Vec<_>>().join(", ")
    )
}

/// The attachment path an identifier names, or `None` when it names an engram.
///
/// A leading `./` is folded and the reserved folder segment is canonicalized by
/// [`crystalline_core::canonical_asset_path`], so `./Assets/deck.png` and
/// `assets/deck.png` are the same file. Only the prefix decides: an engram
/// never lives under the reserved folder, which is what makes one verb able to
/// serve both without guessing. A bare `assets` names no file: it is the
/// root engram `assets.md`'s permalink or title.
pub fn attachment_identifier(identifier: &str) -> Option<String> {
    let raw = identifier.trim().trim_start_matches("./");
    // Something has to follow the folder: a bare `assets` (or `Assets`) is
    // the permalink or title of a root engram `assets.md`, which is ordinary
    // knowledge, never the folder itself.
    crystalline_core::canonical_asset_path(raw)
        .filter(|path| path.len() > crystalline_core::ASSETS_PREFIX.len())
}

/// The acknowledgments an engram's markdown carries.
fn acks_of(source: &str) -> Vec<EvolveAck> {
    parse_engram(source)
        .ok()
        .and_then(|e| {
            e.frontmatter
                .extra
                .get(EVOLVE_ACK_KEY)
                .map(EvolveAck::parse_list)
        })
        .unwrap_or_default()
}

/// Whether the engram acknowledges `rule` at all, or - when `scope` names a
/// pair - acknowledges that pair.
///
/// Case-folded on the rule, like every other rule comparison on this path: a
/// hand-written `- { rule: v101 }` suppresses findings, so it has to be
/// findable - and withdrawable - too. The scope is compared exactly, being one
/// value the sweep renders rather than something anybody types.
fn has_ack(source: &str, rule: &str, scope: Option<&str>) -> bool {
    acks_of(source).iter().any(|a| ack_names(a, rule, scope))
}

/// Whether one entry is what `rule` and an optional `scope` name. The scope
/// half is what makes a withdrawal able to take one twin pair back and leave
/// the engram's other pair silenced; without one, every entry for the rule is
/// named.
///
/// An entry that carries no scope of its own - a hand-written line, or an
/// acknowledgment given before its rule fired - is never what a named pair
/// means: it was given for nothing in particular, so a request naming a pair
/// leaves it alone rather than removing an answer it did not ask about.
fn ack_names(entry: &EvolveAck, rule: &str, scope: Option<&str>) -> bool {
    entry.rule.eq_ignore_ascii_case(rule)
        && match scope {
            Some(scope) => entry.scope.as_deref() == Some(scope),
            None => true,
        }
}

/// The engram's markdown with the acknowledgment `rule` and an optional
/// `scope` name dropped, and every other entry left exactly as it was.
/// Removing the last one removes the key rather than leaving an empty one
/// ([`set_evolve_ack`] on an empty slice).
///
/// The one removal both surfaces run: Fluid's withdraw
/// ([`Engine::unacknowledge_finding_as`]) and an agent's `remove <rule-id>`
/// value. They differ in how they report an entry that is not there - a
/// `false` the REST layer answers as a 404, an error the agent reads - which is
/// why the presence test is [`has_ack`] beside this rather than folded into it,
/// and in that only the first can name a pair: the agent's value form carries a
/// rule id and nothing else, so it takes every entry the rule has.
fn without_ack(source: &str, rule: &str, scope: Option<&str>) -> String {
    let kept: Vec<EvolveAck> = acks_of(source)
        .into_iter()
        .filter(|a| !ack_names(a, rule, scope))
        .collect();
    set_evolve_ack(source, &kept)
}

/// The engram's acknowledgments with `entry` folded in: **one entry per rule,
/// except for a pair-scoped rule, which keeps one per pair**. Re-acknowledging
/// replaces what the entry said rather than stacking a second line nobody
/// reads. The replacement keeps the original position, which keeps a
/// hand-ordered list hand-ordered.
///
/// The exception is [`crystalline_index::is_pair_scoped`] - `V112`, `V301` and
/// `V302` - and it exists because a twin finding, like a possible contradiction
/// or a pair of close folders, is about a pair rather than about the engram:
/// an engram that twins two others carries two twin findings and neither is the
/// engram's answer about the rule. Keying those by rule alone made the second
/// acknowledgment overwrite the first, which silenced one pair and left the
/// other standing with somebody else's note on it. Every other rule's entry
/// **is** that answer, so replacing it on re-acknowledgment is what keeps
/// exactly one entry there however often the evidence moves, and that in turn
/// is what lets a later drift come back marked stale (the sweep can only call
/// an entry stale when it is the only one for its rule). That is the rule even
/// for one that can fire more than once on an engram - `V103` fires once per
/// reciprocal pair - and the cost is deliberate: those findings share the one
/// entry, so the second acknowledgment replaces the first and the finding it
/// was not given for comes back stale wearing that note.
///
/// A scope-less entry - what a hand-written line or an acknowledgment given
/// before the rule fires carries - is a pair of its own under the pair-scoped
/// rule, and keeps matching whatever that rule finds.
fn merged_acks(source: &str, entry: EvolveAck) -> Vec<EvolveAck> {
    let per_pair = crystalline_index::is_pair_scoped(&entry.rule);
    let mut entries = acks_of(source);
    let mut replaced = false;
    entries.retain_mut(|existing| {
        if !existing.rule.eq_ignore_ascii_case(&entry.rule)
            || (per_pair && existing.scope != entry.scope)
        {
            return true;
        }
        // A hand-edited file may name one key twice; the entry just written is
        // the survivor and the rest go, so the list stays one entry per key.
        if replaced {
            return false;
        }
        *existing = entry.clone();
        replaced = true;
        true
    });
    if !replaced {
        entries.push(entry);
    }
    entries
}

/// One acknowledgment as a surface renders it.
fn ack_json(entry: &EvolveAck) -> Value {
    json!({
        "rule": entry.rule,
        "scope": entry.scope,
        "note": entry.note,
        "by": entry.by,
        "at": entry.at.map(|at| at.rfc3339()),
    })
}

/// The `assets/` path an engram's `analyzes` claim names, or `None` when it
/// claims nothing under the folder.
///
/// `analyzes` is ordinary custom frontmatter (the agent's act of claiming an
/// attachment it read), so the value is whatever was written there: a leading
/// `./` is stripped and the folder segment is folded to its canonical
/// spelling, and anything that does not address the reserved folder at all is
/// not a claim.
pub(crate) fn asset_claim(fm: &Frontmatter) -> Option<String> {
    let raw = fm.extra.get("analyzes")?.as_str()?.trim();
    crystalline_core::canonical_asset_path(raw.trim_start_matches("./"))
}

/// The acknowledgments an engram carries, as the sweep reads them.
///
/// The provenance the file records (`by`, `at`) is left behind here on purpose:
/// the detectors decide whether an acknowledgment still matches its evidence,
/// never who gave it. Malformed entries are skipped by
/// [`EvolveAck::parse_list`], so a hand-edited line costs its own entry and
/// nothing else.
fn ack_entries(fm: &Frontmatter) -> Vec<AckEntry> {
    let Some(value) = fm.extra.get(EVOLVE_ACK_KEY) else {
        return Vec::new();
    };
    EvolveAck::parse_list(value)
        .into_iter()
        .map(|a| AckEntry {
            rule: a.rule,
            scope: a.scope,
            note: a.note,
        })
        .collect()
}

/// The moving engram's text with every renamed attachment reference - in the
/// body and in the `analyzes` claim - pointing at the name the file took at
/// the destination.
///
/// String surgery on both halves, never a re-emit: the frontmatter claim is
/// replaced line-wise by [`set_frontmatter_field`] and the body only where a
/// link destination actually changes, so a move that renames one attachment
/// leaves every other byte of the engram exactly as its author wrote it.
fn rewrite_carried_refs(content: &str, renames: &BTreeMap<String, String>) -> String {
    if renames.is_empty() {
        return content.to_string();
    }
    let Ok(parsed) = parse_engram_lossless(content) else {
        // An engram the parser refuses still moves, so its references still
        // have to follow; without a frontmatter span the whole text is the
        // body.
        return rewrite_asset_refs(content, renames);
    };
    let body = rewrite_asset_refs(&content[parsed.body_span.clone()], renames);
    let mut out = format!("{}{}", &content[..parsed.body_span.start], body);
    if let Some(renamed) = asset_claim(&parsed.engram.frontmatter).and_then(|c| renames.get(&c)) {
        out = set_frontmatter_field(&out, "analyzes", renamed);
    }
    out
}

/// Every `assets/` link destination in a body pointed at its new name.
///
/// A `./` prefix and a `#fragment` are spellings of the reference rather than
/// parts of the path, so both survive untouched and only the path between them
/// changes. Fenced code is skipped exactly as
/// [`crystalline_core::find_asset_refs`] skips it, so an example in a snippet
/// is never rewritten into a path the snippet did not mean.
fn rewrite_asset_refs(body: &str, renames: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(body.len());
    let mut fence = crystalline_core::FenceTracker::new();
    for line in body.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        if fence.in_fence(text) {
            out.push_str(line);
            continue;
        }
        out.push_str(&rewrite_line_asset_refs(line, renames));
    }
    out
}

/// One line's `](assets/...)` destinations rewritten, every other byte of the
/// line copied through.
fn rewrite_line_asset_refs(line: &str, renames: &BTreeMap<String, String>) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    // How much of the line is already in `out`, so the untouched runs between
    // two rewritten destinations are copied exactly once.
    let mut copied = 0usize;
    let mut idx = 0usize;
    while let Some(hit) = line[idx..].find("](") {
        let open = idx + hit + 2;
        // Markdown allows balanced parentheses inside a destination, so the
        // closing one is the depth-zero `)`, the same scan core's reference
        // scanner runs.
        let mut depth = 1usize;
        let mut end = None;
        for (offset, byte) in bytes[open..].iter().enumerate() {
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        idx = end + 1;
        let inside = &line[open..end];
        // The destination is the first token; a title clause may follow it.
        // Only an ASCII space or control character ends it, as core's
        // reference scanner reads it, so a U+3000 in a name stays in it.
        let ends = crystalline_core::reflection::links::ends_destination;
        let leading = inside.len() - inside.trim_start_matches(ends).len();
        let target = inside[leading..].split(ends).next().unwrap_or("");
        if target.is_empty() {
            continue;
        }
        // Where that token starts in the line, so the rewrite lands on the
        // path itself rather than on the whitespace in front of it.
        let start = open + leading;
        let dot = if target.starts_with("./") { 2 } else { 0 };
        let path_end = target[dot..]
            .find('#')
            .map_or(target.len(), |offset| dot + offset);
        let Some(renamed) = renames.get(&target[dot..path_end]) else {
            continue;
        };
        out.push_str(&line[copied..start + dot]);
        out.push_str(renamed);
        copied = start + path_end;
    }
    out.push_str(&line[copied..]);
    out
}

#[cfg(test)]
mod asset_ref_tests {
    use super::*;

    /// A carried attachment whose name holds a U+3000 or a U+00A0 is one
    /// destination, so the rewrite replaces the whole path and keeps the
    /// title, the same cut core's reference scanner makes.
    #[test]
    fn a_unicode_space_in_an_asset_name_is_rewritten_whole() {
        let renames = BTreeMap::from([
            (
                "assets/a\u{3000}b.png".to_string(),
                "assets/a\u{3000}b-2.png".to_string(),
            ),
            (
                "assets/c\u{a0}d.pdf".to_string(),
                "assets/c\u{a0}d-2.pdf".to_string(),
            ),
        ]);
        let body = "![x](./assets/a\u{3000}b.png#right) [d](assets/c\u{a0}d.pdf \"T\")\n";
        assert_eq!(
            rewrite_asset_refs(body, &renames),
            "![x](./assets/a\u{3000}b-2.png#right) [d](assets/c\u{a0}d-2.pdf \"T\")\n"
        );
    }
}

/// A file's modification instant in the spelling the sync walker records, so a
/// row written here and a row written by a scan compare equal.
pub(crate) fn asset_modified(abs: &Path) -> String {
    let mtime = std::fs::metadata(abs)
        .map(|meta| mtime_secs(&meta))
        .unwrap_or_else(|_| time::now().unix_seconds());
    Stamp::from_unix(mtime, 0)
        .unwrap_or(Stamp::UNIX_EPOCH)
        .rfc3339()
}

/// The miss message every attachment verb reports, one spelling.
pub(crate) fn missing_attachment(domain: &str, path: &str) -> String {
    format!("no attachment '{path}' in domain '{domain}'")
}

/// The refusal an over-cap attachment earns, one spelling for the write path
/// and the read path so a file and an upload of the same size are refused in
/// the same words.
fn over_cap_error(path: &str, size: u64) -> String {
    format!(
        "attachment '{path}' is {size} bytes, over the {} byte ceiling",
        crystalline_core::MAX_ATTACHMENT_BYTES
    )
}

/// Whether a forward-slashed domain-relative path lands under the reserved
/// `assets/` prefix, where attachments live and no engram is ever written.
///
/// A folder called `assets-notes` is an ordinary folder, and so is an engram
/// file called `assets.md`: only the folder itself and what sits inside it is
/// reserved.
///
/// The decision itself is [`crystalline_core::is_under_assets`], the one
/// classifier the sync walk and the daemon's watcher ask too, so the
/// reservation cannot mean one thing to a write and another to a scan. This
/// wrapper only strips the leading `./` and the surrounding slashes a caller
/// may have typed. Callers pass an already normalized path (see
/// [`normalize_rel`]), so a `..` segment can no longer walk in behind the
/// check.
fn is_assets_reserved(rel: &str) -> bool {
    crystalline_core::is_under_assets(rel.trim_start_matches("./").trim_matches('/'))
}

/// A caller-supplied domain-relative path as one normalized, forward-slashed
/// string: a leading `./` stripped, surrounding slashes trimmed, empty and `.`
/// segments dropped.
///
/// `..` segments deliberately survive, because normalizing them away would
/// resolve a path the caller never asked for. They are refused instead, by the
/// [`is_contained_rel`] screen every call site runs straight afterwards, which
/// is what makes the reserved-name and reserved-prefix checks that follow
/// decidable on the text alone.
fn normalize_rel(raw: &str) -> String {
    raw.trim_start_matches("./")
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// The refusal a write earns by aiming outside the domain root.
fn escapes_root_error(rel: &str) -> String {
    format!(
        "'{rel}' is not a domain-relative destination: a path may not climb out of the domain root with a `..` segment or name an absolute path."
    )
}

/// The refusal an engram write earns by aiming at the reserved `assets/`
/// prefix.
fn assets_reserved_error(rel: &str) -> String {
    format!(
        "'{rel}' sits under the reserved {} folder: assets is reserved for attachments, so nothing under it is an engram. Choose another folder or destination.",
        crystalline_core::ASSETS_PREFIX
    )
}

/// The refusal an engram verb earns by aiming into a domain's Reflection.
fn reflection_reserved_error(rel: &str) -> String {
    format!(
        "'{rel}' sits in this domain's Reflection (reflections/): it holds documents for people, not engrams. Work on it with read_reflection and write_reflection, or pick another folder for the engram."
    )
}

/// The one destination refusal of an engram verb: the attachment folder, as
/// it always was, and the Reflection folder under `mode`. A destination
/// screen passes the declared switch (`ReflectionMode::declared`), so no new
/// engram lands in the folder while a switch waits for it to empty.
fn refuse_reserved_destination(rel: &str, mode: ReflectionMode) -> Result<()> {
    if is_assets_reserved(rel) {
        return Err(EngineError::Invalid(assets_reserved_error(rel)));
    }
    let normalized = rel.trim_start_matches("./").trim_matches('/');
    if let PathClass::Reflection(_) =
        crystalline_core::DomainLayout::bare(mode).classify(normalized)
    {
        return Err(EngineError::Invalid(reflection_reserved_error(rel)));
    }
    Ok(())
}

/// Put a mirror's failure on a draft's receipt, when there was one.
///
/// One field on every routed verb, so a caller learns the same thing the same
/// way whichever verb it called, and a receipt with no such field means the
/// draft is mirrored.
pub(crate) fn note_unmirrored(receipt: &mut Value, warning: Option<String>) {
    if let Some(text) = warning {
        receipt["draft_warning"] = json!(text);
    }
}

/// Put the domain-spelling normalization count on a receipt, only when a
/// write actually rewrote one: a caller reads no key at all as "nothing was
/// respelled", the same silence [`note_unmirrored`] keeps for an ordinary
/// write.
pub(crate) fn note_domain_names_normalized(receipt: &mut Value, normalized: usize) {
    if normalized > 0 {
        receipt["domain_names_normalized"] = json!(normalized);
    }
}

/// The sentence an edit receipt carries when `insert_after_section` put a
/// block that opens with a heading after the target's whole section.
pub const PLACED_AFTER_SECTION_GUIDANCE: &str = "The content opens with a heading of the section's own level or higher, so it was placed after the whole section instead of under its heading. To put content right under the heading, send it without a heading.";

/// The sentence an edit receipt carries when a section edit dropped a repeat
/// of the section's own heading from its content.
pub const HEADING_STRIPPED_GUIDANCE: &str = "Content repeated the section's own heading; it was dropped, since the heading stays. Send only the body next time.";

/// The line an agent gets, once per session, on a tool answer about a domain
/// with a pending rename question. `{from}` and `{to}` are the two names.
pub(crate) const RENAME_PENDING_GUIDANCE: &str = "This domain was renamed from {from} to {to} in its MANIFEST. Tell the person they can finish the rename in Fluid (the banner on the domain) or with `crystalline doctor --fix`; if nobody is there to ask, leave it.";

/// The sentence an edit or write receipt carries when the MANIFEST it just
/// changed draws an error from the MANIFEST rules.
pub const MANIFEST_BROKEN_GUIDANCE: &str =
    "This MANIFEST now breaks routing for this domain; fix it before you move on.";

/// Add one sentence to a receipt's `guidance`, after whatever is there.
///
/// Appending rather than assigning because more than one part of the server
/// has something to tell the caller about one write - the engine about the
/// text it landed, the similar advisory about the engrams it found beside
/// it - and each of them runs without knowing about the others. An assignment
/// would let the last one to run silently erase what the first said.
pub(crate) fn add_guidance(receipt: &mut Value, sentence: &str) {
    let Value::Object(map) = receipt else {
        return;
    };
    let joined = match map.get("guidance").and_then(Value::as_str) {
        Some(existing) if !existing.is_empty() => format!("{existing} {sentence}"),
        _ => sentence.to_string(),
    };
    map.insert("guidance".to_string(), Value::String(joined));
}

/// Say on an edit receipt that the section edit dropped a repeated heading:
/// which heading, and one sentence on why and what to send next time.
///
/// The repeat is dropped rather than refused because nobody means it, and
/// said out loud because an agent that is only ever corrected in silence
/// learns nothing and keeps sending it.
fn note_placed_after_section(receipt: &mut Value, placed: bool) {
    if placed {
        receipt["placed_after_section"] = json!(true);
        add_guidance(receipt, PLACED_AFTER_SECTION_GUIDANCE);
    }
}

fn note_heading_stripped(receipt: &mut Value, stripped: Option<String>) {
    if let Some(heading) = stripped {
        receipt["heading_stripped"] = json!(heading);
        add_guidance(receipt, HEADING_STRIPPED_GUIDANCE);
    }
}

/// The sentence a read-only domain refuses a write with:
/// `'<domain>' is read-only; its owner or a manager switches read_only off in the domain policies`.
/// One spelling for the engine, REST, Fluid and the write-block reason
/// (`WriteBlock::DomainLocked`).
pub fn read_only_sentence(domain: &str) -> String {
    format!(
        "'{domain}' is read-only; its owner or a manager switches read_only off in the domain policies"
    )
}

/// The sentence a domain whose GitHub repository is archived refuses a
/// write with, for everybody (instance admins and the machine owner
/// included): `'<domain>' is read-only because its GitHub repository
/// <owner/name> is archived; ...`. One spelling for the engine, REST and the
/// write-block reason (`WriteBlock::RepositoryArchived`).
pub fn archived_sentence(domain: &str, repo: &str) -> String {
    format!(
        "'{domain}' is read-only because its GitHub repository {repo} is archived; reading still \
         works, and the domain can change again once the repository is unarchived on GitHub"
    )
}

/// Whether a text write of the MANIFEST that changes `key` must pass the
/// policy gate: every key a manager changes, except the three the engine
/// fills in itself under the caller's scope (`reflection_home` at a
/// Reflection switch-on, `evolve_home` at a scheduled evolve run's claim,
/// `team` at a share). A person never sets those by hand: the policies
/// refuse them.
pub(crate) fn text_gated_policy(key: &str) -> bool {
    text_gated_policy_in(crystalline_core::policy_registry(), key)
}

/// [`text_gated_policy`] against `registry`, so a test can hand it a key
/// marked `admin`; today none is.
fn text_gated_policy_in(registry: &[crystalline_core::PolicyKey], key: &str) -> bool {
    !matches!(
        key,
        crystalline_core::REFLECTION_HOME_KEY
            | crystalline_core::EVOLVE_HOME_KEY
            | crystalline_core::TEAM_KEY
    ) && policy_role_in(registry, key).is_some()
}

/// Who changes `key` by `registry`, or `None` for a key it does not know.
fn policy_role_in(
    registry: &[crystalline_core::PolicyKey],
    key: &str,
) -> Option<crystalline_core::PolicyRole> {
    registry
        .iter()
        .find(|spec| spec.key == key)
        .map(|spec| spec.changed_by)
}

/// What a write call names, for [`Engine::writes_manifest_as_manager`]:
/// whether it is the domain's own MANIFEST is answered from this. A move has
/// no target here: it never passes that rule.
#[derive(Debug, Clone, Copy)]
pub enum ManifestTarget<'a> {
    /// An existing engram, by identifier: an edit, a save or a delete.
    Engram(&'a str),
    /// A capture's destination.
    Capture {
        /// The folder the capture is filed under.
        folder: Option<&'a str>,
        /// The title its file name and permalink are made from.
        title: &'a str,
        /// Whether it replaces what answers to its permalink.
        overwrite: bool,
    },
}

/// The permalink a MANIFEST answers to.
const MANIFEST_PERMALINK: &str = "manifest";

/// The sentence a policy key only an instance admin changes
/// ([`crystalline_core::PolicyRole::Admin`]) refuses everybody else with.
/// One spelling for the engine, REST and MCP.
pub fn admin_policy_sentence(key: &str) -> String {
    format!("only an instance admin may change `{key}`")
}

/// Whether `scope` holds the instance admin role: the machine owner, or an
/// account its surface resolved as an admin. The open tier never does, as
/// MCP `configure` and the JSON API read it.
pub(crate) fn is_instance_admin(scope: &crate::scope::Scope) -> bool {
    matches!(
        scope,
        crate::scope::Scope::Unrestricted | crate::scope::Scope::User { admin: true, .. }
    )
}

/// [`Engine::policy_key_refusal`] against `registry`.
fn policy_key_refusal_in(
    registry: &[crystalline_core::PolicyKey],
    domain: &str,
    key: &str,
) -> EngineError {
    EngineError::Forbidden(match policy_role_in(registry, key) {
        Some(crystalline_core::PolicyRole::Admin) => admin_policy_sentence(key),
        _ => format!(
            "only a manager of '{domain}', its owner or an instance admin may change `{key}`"
        ),
    })
}

/// [`admin_key_refusal_in`] against the registry.
pub(crate) fn admin_key_refusal(key: &str, scope: &crate::scope::Scope) -> Option<EngineError> {
    admin_key_refusal_in(crystalline_core::policy_registry(), key, scope)
}

/// The refusal `scope` earns for `key` before any domain right is asked,
/// when `registry` marks the key [`crystalline_core::PolicyRole::Admin`] and
/// `scope` is no instance admin. `None` for every other key and caller.
fn admin_key_refusal_in(
    registry: &[crystalline_core::PolicyKey],
    key: &str,
    scope: &crate::scope::Scope,
) -> Option<EngineError> {
    (policy_role_in(registry, key) == Some(crystalline_core::PolicyRole::Admin)
        && !is_instance_admin(scope))
    .then(|| EngineError::Forbidden(admin_policy_sentence(key)))
}

#[cfg(test)]
mod policy_gate_tests {
    use super::*;
    use crate::scope::Scope;
    use crystalline_core::{PolicyKey, PolicyRole};

    /// A registry with one key a manager changes and one only an instance
    /// admin changes, as the real one will have once a key is `admin`.
    fn stand_in() -> [PolicyKey; 2] {
        [
            PolicyKey {
                key: "guarded",
                kind: crystalline_core::PolicyKind::Choice,
                values: &["on", "off"],
                default: "off",
                meaning: "A stand-in key only an admin changes.",
                changed_by: PolicyRole::Admin,
            },
            PolicyKey {
                key: "sharing",
                kind: crystalline_core::PolicyKind::Choice,
                values: &["proposal", "direct"],
                default: "proposal",
                meaning: "A stand-in manager key.",
                changed_by: PolicyRole::Manager,
            },
        ]
    }

    fn user(admin: bool) -> Scope {
        Scope::User {
            account: "ada".into(),
            admin,
        }
    }

    /// A text write of the MANIFEST gates an admin key as it gates a
    /// manager's key; the keys the engine fills in and unknown keys stay
    /// out.
    #[test]
    fn a_text_write_gates_an_admin_key_too() {
        let registry = stand_in();
        assert!(text_gated_policy_in(&registry, "sharing"));
        assert!(text_gated_policy_in(&registry, "guarded"));
        assert!(!text_gated_policy_in(&registry, "nonsense"));
        assert!(!text_gated_policy(crystalline_core::TEAM_KEY));
        assert!(!text_gated_policy(crystalline_core::REFLECTION_HOME_KEY));
        assert!(!text_gated_policy(crystalline_core::EVOLVE_HOME_KEY));
    }

    /// An admin key needs an instance admin whatever the domain right: a
    /// manager who is not one, the open tier and an agent are refused with
    /// the admin sentence; the machine owner and an admin account pass to
    /// the domain gate. A manager's key is never this gate's.
    #[test]
    fn an_admin_key_needs_an_instance_admin() {
        let registry = stand_in();
        let sentence = |scope: &Scope| {
            admin_key_refusal_in(&registry, "guarded", scope).map(|e| match e {
                EngineError::Forbidden(text) => text,
                other => panic!("not a refusal: {other:?}"),
            })
        };
        let wanted = Some("only an instance admin may change `guarded`".to_string());
        assert_eq!(sentence(&user(false)), wanted);
        assert_eq!(sentence(&Scope::Anonymous), wanted);
        assert_eq!(
            sentence(&Scope::OpenTierIdentity {
                account: "ada".into()
            }),
            wanted
        );
        assert_eq!(sentence(&user(true)), None);
        assert_eq!(sentence(&Scope::Unrestricted), None);
        assert!(admin_key_refusal_in(&registry, "sharing", &user(false)).is_none());
        assert!(admin_key_refusal_in(&registry, "nonsense", &user(false)).is_none());
    }

    /// The refusal names the rule the key has: the manager rule for a
    /// manager's key, the admin rule for an admin key.
    #[test]
    fn the_refusal_names_the_rule_of_the_key() {
        let registry = stand_in();
        let text = |key: &str| policy_key_refusal_in(&registry, "lab", key).to_string();
        assert_eq!(
            text("sharing"),
            "only a manager of 'lab', its owner or an instance admin may change `sharing`"
        );
        assert_eq!(
            text("guarded"),
            "only an instance admin may change `guarded`"
        );
    }
}

/// Whether `rel` is the MANIFEST's path exactly, the file routing reads on a
/// case-sensitive file system.
pub(crate) fn is_manifest_path(rel: &str) -> bool {
    rel == "MANIFEST.md"
}

/// Refuse `text` as a MANIFEST when it is a skill engram, for every caller.
/// A skill owns the files under its folder in `assets/skills/`, and renaming
/// or deleting it moves or deletes them, so a MANIFEST that was one would
/// reach past itself; and a MANIFEST must say `type: manifest` (M002).
pub(crate) fn refuse_skill_manifest_text(text: &str) -> Result<()> {
    if is_skill_text(text) {
        return Err(EngineError::Invalid(MANIFEST_NO_SKILL.to_string()));
    }
    Ok(())
}

/// What [`refuse_skill_manifest_text`] answers.
pub(crate) const MANIFEST_NO_SKILL: &str = "a MANIFEST cannot be a skill engram: keep `type: \
                                            manifest` and write the skill as an engram of its own";

/// Refuse a write that resolved the MANIFEST of `domain` by its permalink
/// `manifest` when that permalink names the engram at `rel`, which is not
/// the MANIFEST: an editor gave the permalink away. Every write that finds
/// the MANIFEST this way (the policies, the whole-MANIFEST save, a domain
/// rename, the name write-back, the team marker) writes the MANIFEST and
/// nothing else, whoever asks.
pub(crate) fn refuse_unless_manifest_row(domain: &str, rel: &str) -> Result<()> {
    if is_manifest_path(rel) {
        return Ok(());
    }
    Err(EngineError::Conflict(format!(
        "the permalink 'manifest' in '{domain}' names another engram than its MANIFEST; give \
         the MANIFEST its permalink back first"
    )))
}

/// Why an import leaves out a file under `reflections/` where a Reflection
/// keeps that folder; re-exported so the archive screen gives the same words.
pub use crystalline_core::reflection::REFLECTION_NOT_IMPORTED;

/// Why a move or a delete of a file domain's MANIFEST is refused: a domain
/// needs it, and routing reads it.
pub(crate) const MANIFEST_REQUIRED: &str =
    "MANIFEST.md is required for a domain. Edit it instead, or remove the domain to drop it.";

/// Refuse a move or a delete that would take a file domain's MANIFEST away
/// (Jordi's decision, 2026-10-15). Compared in any letter case, as the
/// write checks compare it. A virtual domain's MANIFEST row is left as it
/// was: deleting it empties its routing, and a virtual domain keeps no
/// Reflection to switch.
pub(crate) fn refuse_manifest_removal(source: &ContentSource, rel: &str) -> Result<()> {
    if matches!(source, ContentSource::File { .. }) && names_the_manifest(rel) {
        return Err(EngineError::Invalid(MANIFEST_REQUIRED.to_string()));
    }
    Ok(())
}

/// Whether `rel` names the MANIFEST in any letter case. The write and move
/// checks use this: a case-insensitive file system (the macOS and Windows
/// defaults) opens `manifest.md` as the very `MANIFEST.md` routing reads.
/// Public so the archive import and the MCP path checks ask the same rule.
pub fn names_the_manifest(rel: &str) -> bool {
    rel.eq_ignore_ascii_case("MANIFEST.md")
}

/// Put the MANIFEST rules' findings about `text` on a receipt, when there are
/// any; a clean MANIFEST adds nothing, so its receipt is the one it always was.
///
/// **Why a receipt carries them.** A MANIFEST is the one engram whose text is
/// also configuration: its `## When to Use` bullets are what every session is
/// routed by. An edit that empties that section, or doubles its heading so
/// the reader keeps the empty first one, breaks routing for the whole domain,
/// and nothing said so - the rules that notice ran only when somebody ran
/// validate. The receipt is the moment the agent that did it is still there to
/// fix it. Nothing is refused: a MANIFEST in the middle of a rewrite may be
/// wrong for one step, and the finding is advice.
///
/// The rules are the core's own ([`crystalline_core::verify::check_manifest_source`]),
/// the ones validate runs, under the domain's own `.crystalline.yaml`
/// overrides, so the receipt and validate cannot disagree about one text.
/// With no domain root handed in: `M105` stats the provisioned folders on
/// disk, which says nothing about a draft, a live document or a virtual
/// domain, and validate still raises it.
fn note_manifest_findings(receipt: &mut Value, text: &str, verify: Option<&VerifyConfig>) {
    let issues = crystalline_core::verify::check_manifest_source(
        Path::new("MANIFEST.md"),
        text,
        None,
        verify,
    );
    if issues.is_empty() {
        return;
    }
    let breaks_routing = issues
        .iter()
        .any(|issue| issue.severity == crystalline_core::Severity::Error);
    receipt["manifest_findings"] = Value::Array(
        issues
            .into_iter()
            .map(|issue| {
                json!({
                    "code": issue.rule,
                    "severity": issue.severity,
                    "message": issue.message,
                    "line": issue.line,
                })
            })
            .collect(),
    );
    if breaks_routing {
        add_guidance(receipt, MANIFEST_BROKEN_GUIDANCE);
    }
}

/// The dialect lints of the text just written, so an agent hears about an
/// unknown status colour or callout kind on the write that made it. Absent
/// when there is nothing to say. The caller picks the lint: an engram's own
/// (with Q008) or a reflection page's (without), and passes the domain's
/// `verify` block so a rule the domain turned off or re-levelled reads here
/// the way validate reports it.
fn note_markdown_findings(
    receipt: &mut Value,
    findings: Vec<crystalline_core::MarkdownFinding>,
    verify: Option<&VerifyConfig>,
) {
    let findings = crystalline_core::verify::markdown_findings_under(findings, verify);
    if findings.is_empty() {
        return;
    }
    receipt["markdown_findings"] = Value::Array(
        findings
            .into_iter()
            .map(|f| {
                json!({
                    "code": f.code,
                    "severity": f.severity,
                    "message": f.message,
                    "line": f.line,
                })
            })
            .collect(),
    );
}

/// What a draft's receipt says when the row landed and this machine could not
/// mirror it under the state directory.
///
/// One string for both shapes a draft's mirror can take: an ordinary write,
/// and a tombstone, which `deleted` tells apart. Teaching text rather than a
/// diagnostic: for a write, the draft is there and usable, the one thing that
/// would lose it is named, and so is the way to make the copy exist again.
/// For a tombstone a wipe does not lose an edit, it drops the tombstone row
/// itself and finds nothing in the journal to restore, so the base row comes
/// back - the deletion is reverted and the engram reappears - and "write it
/// again" is not a remedy there (the path already resolves as absent for its
/// author, so a second delete only answers "no engram"). The underlying error
/// rides along because the cause is almost always a state directory that is
/// not writable, which the reader can see and fix.
pub(crate) fn unmirrored(
    domain: &str,
    actor: &str,
    path: &str,
    reason: &std::io::Error,
    deleted: bool,
) -> String {
    if deleted {
        format!(
            "the deletion of '{path}' landed in the index, but this machine could not mirror it \
             under its state directory ({reason}), so a 'crystalline reindex --wipe' would drop \
             the tombstone and find nothing in the journal to restore, bringing the base row back \
             - the deletion is reverted and the engram reappears; make the overlays folder for \
             domain '{domain}' writable, or share the change while it is still here. Nobody but \
             '{actor}' can see it either way."
        )
    } else {
        format!(
            "the draft of '{path}' landed in the index, but this machine could not mirror it under \
             its state directory ({reason}), so a 'crystalline reindex --wipe' would lose it; make \
             the overlays folder for domain '{domain}' writable and write again to mirror it, or \
             share the change while it is still here. Nobody but '{actor}' can see it either way."
        )
    }
}

#[cfg(test)]
mod unmirrored_tests {
    use super::*;

    fn io_error() -> std::io::Error {
        std::io::Error::other("permission denied")
    }

    /// The tombstone shape names the reappearance on a wipe and never offers
    /// "write again", which is not a remedy for a deletion.
    #[test]
    fn the_tombstone_wording_names_reappearance_and_drops_write_again() {
        let text = unmirrored("jordi", "human:jordi", "notes/old", &io_error(), true);
        assert!(
            text.contains("reappears"),
            "tombstone wording must name the reappearance, got: {text}"
        );
        assert!(
            !text.contains("write again"),
            "tombstone wording must not offer to write again, got: {text}"
        );
        assert!(
            text.contains("share the change while it is still here"),
            "tombstone wording must still offer to share, got: {text}"
        );
    }

    /// The ordinary draft shape keeps offering "write again", which is the
    /// remedy a lost edit actually has.
    #[test]
    fn the_draft_wording_keeps_write_again() {
        let text = unmirrored("jordi", "human:jordi", "notes/old", &io_error(), false);
        assert!(
            text.contains("write again"),
            "draft wording must offer to write again, got: {text}"
        );
    }
}

/// A browse prefix as a lowercased folder prefix: empty for the root, and
/// otherwise ending in the slash that makes it a folder. The Rust counterpart
/// of the backends' own `folder_slash`, used to cut draft paths to the level
/// being browsed.
pub(crate) fn folder_slash_lower(prefix: &str) -> String {
    if prefix.is_empty() {
        return String::new();
    }
    let mut out = prefix.to_lowercase();
    if !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// The descriptor of one overlay entry, read out of the document the row
/// carries.
///
/// `None` for a tombstone, which is a deletion rather than an engram, and for a
/// row whose markdown no longer parses - a draft nobody can read is a draft
/// nothing can traverse either. The `id` is the draft row's OWN id, which is
/// the whole point: it is the key its observations, relations, links and chunks
/// hang off, so a traversal seeded with it walks the edges its author wrote.
pub(crate) fn overlay_descriptor(
    domain: &str,
    domain_id: crystalline_index::DomainId,
    entry: &crystalline_index::StoredEngram,
) -> Option<EngramDescriptor> {
    if entry.tombstone {
        return None;
    }
    let engram = parse_engram(&entry.content).ok()?;
    let record = EngramRecord::from_engram(&engram, &entry.path, virtual_stamp(&entry.content));
    Some(EngramDescriptor {
        id: entry.id,
        domain_id,
        domain: domain.to_string(),
        path: entry.path.clone(),
        permalink: entry.permalink.clone(),
        title: record.title,
        engram_type: record.engram_type,
        status: record.status,
    })
}

/// Describe a browse row by the draft standing at its path: the permalink,
/// title, type and status the reader's own document carries, so a listing says
/// what they would open rather than what the file says.
pub(crate) fn overwrite_from_draft(
    row: &mut EngramDescriptor,
    draft: &crystalline_index::StoredEngram,
) {
    row.permalink = draft.permalink.clone();
    row.id = draft.id;
    if let Ok(engram) = parse_engram(&draft.content) {
        let record = EngramRecord::from_engram(&engram, &draft.path, virtual_stamp(&draft.content));
        row.title = record.title;
        row.engram_type = record.engram_type;
        row.status = record.status;
    }
}

/// What one pull's convergence pass did to the drafts standing over a domain
/// that reviews changes before they land.
///
/// How many drafts ended because the folder now says what they said, how many
/// took the team's change, and how many stand as their author's conflict.
/// `Engine::converge_pulled_overlays` is where each of the two is decided.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConvergenceReport {
    /// Entries taken out of the overlay, row and mirror together.
    pub cleared: u64,
    /// Entries standing as their author's conflict after the pass, read as the
    /// gates read them.
    pub diverged: u64,
    /// Drafts this pass rewrote with the team's change.
    pub merged: u64,
}

/// The proposal number a share receipt names, whichever outcome it carried: a
/// fresh proposal reports it at the top level, an update inside the `proposal`
/// it rewrote.
fn proposal_number_of(receipt: &Value) -> Option<u64> {
    receipt["number"]
        .as_u64()
        .or_else(|| receipt["proposal"]["number"].as_u64())
}

/// Drop every recorded FILE conflict whose file is no longer held. A row's
/// conflict is read from the rows and no longer recorded here; the row paths
/// the record still lists are drafts from before that, a frozen list the
/// conflict table reads for an old draft, so they are left exactly as they are.
/// A file path never ends in `.md`, so the two cannot be mistaken for each
/// other.
///
/// `held` is every actor with rows or files in this domain.
fn prune_settled_file_conflicts(
    record: &mut crate::overlay_journal::ConvergenceRecord,
    held: &[ActorHolding],
) {
    record.conflicts.retain(|actor, paths| {
        let holding = held.iter().find(|holding| &holding.actor == actor);
        paths.retain(|at| {
            at.ends_with(".md")
                || holding.is_some_and(|holding| holding.files.iter().any(|file| &file.path == at))
        });
        !paths.is_empty()
    });
}

/// The paths of `actor`'s drafts from before the record, rows and files, whose
/// team file the pull that applied `touched` deleted: each is a path the pull
/// wrote and the snapshot no longer holds. A tombstone is not one: the team
/// deleting what she deleted takes nothing from anybody. A record that cannot
/// be read is skipped here; the gate refuses that draft on its own.
fn deleted_under_old_drafts(
    journal_dir: &Path,
    domain: &str,
    actor: &str,
    rows: &[StoredEngram],
    files: &[crate::overlay_files::FileEntry],
    touched: &HashSet<&str>,
    state: &crystalline_remote::state::OriginState,
) -> Vec<String> {
    let deleted = |path: &str| touched.contains(path) && !state.files.contains_key(path);
    let mut paths = Vec::new();
    for row in rows
        .iter()
        .filter(|row| !row.tombstone && deleted(&row.path))
    {
        if matches!(
            crate::draft_start::load(journal_dir, domain, actor, &row.path),
            Ok(None)
        ) {
            paths.push(row.path.clone());
        }
    }
    for file in files
        .iter()
        .filter(|file| !file.tombstone && deleted(&file.path))
    {
        if matches!(
            crate::draft_start::load_file(journal_dir, domain, actor, &file.path),
            Ok(None)
        ) {
            paths.push(file.path.clone());
        }
    }
    paths
}

/// What [`Engine::take_merge`] did with a merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taken {
    /// Nothing: the row stands as it was, and so does its start.
    Left,
    /// The row took the merge.
    Wrote,
    /// The row already held the merge, so only its start moved on.
    StartOnly,
}

/// What [`Engine::settle_drafts`] did to one actor's rows.
#[derive(Debug, Default)]
struct Settled {
    cleared: u64,
    merged: u64,
}

/// Everything one actor holds in a domain's overlay: the rows they drafted and
/// the files beside them.
///
/// One struct rather than a pair, because every reader of it needs both halves
/// and a pair invited exactly the reading that dropped one of them.
struct ActorHolding {
    actor: String,
    entries: Vec<StoredEngram>,
    files: Vec<crate::overlay_files::FileEntry>,
}

/// Where the team moved the file of this plain draft, if a pull did: the one
/// question the pass asks before it decides a row. Pure.
///
/// A plain draft is one that started at its own path, or an old draft with no
/// record; a draft she moved herself is her move, and the team renaming its
/// source reads as the address taken. The signal is the address plus the
/// deletion: the pull took the team's file away at `entry`'s path (`touched`,
/// and no longer a key of the snapshot), and a page it applied answers to the
/// address the draft holds (`addresses`). Never a path this same actor holds a
/// row at (`own`): no rename may write over a second draft.
fn settle_overlay_entry(
    entry: &StoredEngram,
    start: Option<&crate::draft_start::DraftStart>,
    team_holds_it: bool,
    touched: &HashSet<&str>,
    addresses: &HashMap<String, String>,
    own: &HashSet<&str>,
) -> Option<String> {
    let at = entry.path.as_str();
    let plain = start.is_none_or(|start| start.from.as_deref() == Some(at));
    if entry.tombstone || !plain || team_holds_it || !touched.contains(at) {
        return None;
    }
    addresses
        .get(&entry.permalink)
        .filter(|held| held.as_str() != at && !own.contains(held.as_str()))
        .cloned()
}

/// The addresses the base files a pull applied answer to, permalink to path.
///
/// Read from the base snapshot's own copies rather than the index rows, because
/// this runs before the sync that refreshes those rows - in a share it runs
/// well before it - and an address read from a stale row would answer a
/// question about the folder as it was.
fn pulled_addresses(state_dir: &Path, touched: &HashSet<&str>) -> Result<HashMap<String, String>> {
    let mut addresses = HashMap::new();
    // The key rule the conflict table reads: a log, a listing or a dotfile
    // holds no address, so it never moves a draft.
    for at in touched
        .iter()
        .filter(|at| draft_conflicts::holds_an_address(at))
    {
        let Some(bytes) = crystalline_remote::state::read_base_file(state_dir, at)? else {
            continue;
        };
        // A file that is not an engram at all - a README the team keeps beside
        // its knowledge - answers to no address and takes no part in this.
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let Ok(engram) = parse_engram(text) else {
            continue;
        };
        let record = EngramRecord::from_engram(&engram, at, virtual_stamp(text));
        addresses.insert(record.permalink, (*at).to_string());
    }
    Ok(addresses)
}

/// A synthesized file stamp for a virtual write: the current epoch seconds, the
/// content byte length and its SHA-256. The sha doubles as the CAS token, so a
/// virtual engram gets the same `(mtime, size, sha256)` shape a file write would
/// without ever touching a filesystem.
pub(crate) fn virtual_stamp(content: &str) -> FileStamp {
    FileStamp {
        mtime: time::now().unix_seconds(),
        size: content.len() as u64,
        sha256: sha256_hex(content.as_bytes()),
    }
}

/// What a complete walk's threads files come to, for
/// [`Engine::walk_threads_changes`].
enum WalkThreads {
    /// Compared with the walk before: these threads changed.
    Changed(Vec<crystalline_index::ReflectionPathChange>),
    /// The Reflection is off, or this is the first walk with it in effect
    /// after it was off: the `switched` event covers it.
    Switched,
    /// The first walk since this engine started: nothing to compare with.
    FirstSinceStart,
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    crystalline_index::hex_lower(&hasher.finalize())
}

fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_offset() -> OffsetStamp {
    time::now().to_offset_utc()
}

/// The ISO date `spec` before today, for `timeframe` windows like `7d`, `24h`,
/// `2w`, `3m`, `1y`, read by [`time::timeframe_seconds`]. Falls back to seven
/// days on a parse failure. A window
/// reaching past the earliest date the calendar holds stops there instead of
/// failing, so an agent's `20000y` still lists everything.
fn timeframe_cutoff(spec: &str) -> Option<String> {
    // Hours round up to whole days; what does not read falls back to a week.
    let seconds = time::timeframe_seconds(spec).unwrap_or(7 * 86_400);
    let days = if seconds > 0 {
        (seconds - 1) / 86_400 + 1
    } else {
        0
    };
    let cutoff = time::today_utc().saturating_sub_days(days);
    Some(cutoff.ymd())
}

/// Build engram markdown with auto-filled frontmatter via the core emitter.
/// Metadata date fields are validated against the temporal write contract: a
/// valid ISO date lands in its typed frontmatter position, while a sentinel or
/// null bound is dropped because open-ended validity is expressed by absence. A
/// `verified` supplied as metadata is shape-checked the same way, so a
/// verification is either recorded in the OKF form or the write is refused.
#[allow(clippy::too_many_arguments)]
fn build_markdown(
    engram_type: &str,
    title: &str,
    permalink: &str,
    tags: &[String],
    status: &str,
    recorded_at: &str,
    actor: &str,
    model: Option<&str>,
    now: OffsetStamp,
    metadata: Option<&Value>,
    body: &str,
) -> Result<String> {
    let mut fm = Frontmatter {
        engram_type: engram_type.to_string(),
        title: title.to_string(),
        permalink: Some(permalink.to_string()),
        tags: tags.to_vec(),
        status: Some(status.to_string()),
        ..Frontmatter::default()
    };
    fm.recorded_at = crystalline_core::time::parse_date(recorded_at);
    fm.generated = Some(crystalline_core::Generated {
        by: actor.to_string(),
        model: model.map(str::to_string),
        at: Some(now),
    });
    // Models routinely double-encode nested tool arguments, so an object
    // arriving as a JSON string is accepted by parsing it first.
    let decoded;
    let metadata = match metadata {
        Some(Value::String(raw)) => {
            decoded = serde_json::from_str::<Value>(raw)
                .map_err(|_| EngineError::Invalid("metadata must be an object".into()))?;
            Some(&decoded)
        }
        other => other,
    };
    if let Some(Value::Object(map)) = metadata {
        for (k, v) in map {
            if is_reserved_key(k) {
                continue;
            }
            fm.extra.insert(k.clone(), json_to_yaml(v));
        }
    } else if let Some(other) = metadata
        && !other.is_null()
    {
        return Err(EngineError::Invalid("metadata must be an object".into()));
    }

    crystalline_core::temporal::normalize_temporal_fields(&mut fm)
        .map_err(|e| EngineError::Invalid(e.to_string()))?;
    crystalline_core::temporal::normalize_verified(&mut fm)
        .map_err(|e| EngineError::Invalid(e.to_string()))?;
    // `normalize_verified` promotes a caller-supplied `metadata.verified`
    // into the typed field verbatim, model and all: it enforces the entry's
    // SHAPE, not the same actor rule the verb path applies through
    // `stamped_model` when this write stamps its OWN `generated.by`/model.
    // Run every entry through it here too, or a `human:` actor named in
    // `metadata.verified` keeps a model this same write would have dropped
    // had it arrived through the verb instead.
    for entry in &mut fm.verified {
        entry.model = stamped_model(&entry.by, entry.model.as_deref());
    }

    let engram = Engram {
        frontmatter: fm,
        body: format!("\n{}\n", body.trim_matches('\n')),
        observations: Vec::new(),
        relations: Vec::new(),
        links: Vec::new(),
        headings: Vec::new(),
    };
    Ok(crystalline_core::emit_engram(&engram))
}

/// Frontmatter keys the write tool owns; a caller cannot override them through
/// `metadata`.
fn is_reserved_key(key: &str) -> bool {
    matches!(
        key,
        "type"
            | "title"
            | "permalink"
            | "tags"
            | "status"
            | "recorded_at"
            | "timestamp"
            | "generated"
    )
}

fn json_to_yaml(v: &Value) -> YamlValue {
    match v {
        Value::Null => YamlValue::Null,
        Value::Bool(b) => YamlValue::Bool(*b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                YamlValue::Int(i)
            } else {
                YamlValue::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => YamlValue::String(s.clone()),
        Value::Array(a) => YamlValue::Sequence(a.iter().map(json_to_yaml).collect()),
        Value::Object(o) => YamlValue::Mapping(
            o.iter()
                .map(|(k, v)| (k.clone(), json_to_yaml(v)))
                .collect(),
        ),
    }
}

/// What the daemon adds around each domain of a shared reindex run: the
/// collaboration host claim before a domain is touched, and a refresh of the
/// generated index files after one changed.
///
/// The daemonless CLI needs neither, which is why they are hooks rather than
/// part of [`crystalline_index::reindex_domains`] itself.
struct DaemonReindexHooks<'a> {
    engine: &'a Engine,
    collab: bool,
    /// The domains whose walk was not applied, because another instance took
    /// them over meanwhile for example, and the ones whose reparse failed,
    /// with the reason, for the run's answer.
    lost: std::sync::Mutex<Vec<Value>>,
    /// The domains this run left out before walking them, and the ones whose
    /// comparison it left to a running sync, with the reason.
    skipped: std::sync::Mutex<Vec<Value>>,
    /// [`Engine::walks_no_file_domain`]'s reason, when this engine walks none.
    anonymous: Option<String>,
}

#[async_trait::async_trait]
impl ReindexHooks for DaemonReindexHooks<'_> {
    /// Claim the file-host lock in the driver's first lock window, with the
    /// driver's own store guard, so the claim and the domain's upsert stay in
    /// one window exactly as they were before the loop was shared. A domain
    /// held by another live instance is skipped: the driver neither clears nor
    /// scans it, so a non-host never rebuilds the host's rows out from under
    /// it.
    async fn before_domain(
        &self,
        store: &dyn Store,
        name: &str,
        root: &Path,
    ) -> crystalline_index::Result<bool> {
        if let Some(reason) = &self.anonymous {
            tracing::info!("reindex of '{name}' skipped: {reason}");
            self.skipped
                .lock()
                .unwrap()
                .push(json!({ "domain": name, "reason": reason }));
            return Ok(false);
        }
        if !self.collab {
            return Ok(true);
        }
        // The claim reaches the store through the engine's own helper, which
        // returns the engine's error type; the driver speaks the index crate's,
        // so a failure crosses over as its text. Every failure this call can
        // raise is a store failure to begin with.
        let claim = self
            .engine
            .claim_file_host(store, name, root, false)
            .await
            .map_err(|e| IndexError::db(e.to_string()))?;
        match claim {
            HostClaim::Acquired { .. } => Ok(true),
            HostClaim::HeldByOther(host) => {
                let reason = host_refusal(name, &host);
                tracing::info!("reindex skipped: {reason}");
                self.skipped
                    .lock()
                    .unwrap()
                    .push(json!({ "domain": name, "reason": reason }));
                Ok(false)
            }
        }
    }

    /// Files changed under us, so the generated index files follow. Runs with
    /// no store lock held; the refresh takes it once, briefly, to read the
    /// Reflection mode in effect.
    async fn after_apply(&self, name: &str, report: &SyncReport) {
        self.engine.bump_after_apply(name, report);
        if changed_anything(report) {
            self.engine
                .refresh_index_files(name, touched_by(report))
                .await;
        }
        self.engine.announce_report(name, report, None);
        self.engine.after_host_move_resolved(name, report);
    }

    /// The reparse of a sync, with its guards and its announcements: a domain
    /// a sync compares right now is left to it and named as skipped, and what
    /// this one leaves out is remembered. Never `None`, which would have the driver compare the
    /// domain without them. A domain whose reparse failed is named in the
    /// run's answer, and the run goes on. [`Engine::reindex`] holds the
    /// takeover pass of every domain it walks.
    async fn reparse(&self, name: &str, domain: DomainId, root: &Path) -> Option<SyncReport> {
        let ran = self.engine.reparse_one_walked(name, domain, root, true);
        let Some((report, end)) = ran.await else {
            return Some(SyncReport::default());
        };
        match end {
            sync::ReparseEnd::Done => {}
            // A sync passes through here for a domain that is not behind too.
            sync::ReparseEnd::Beside => {
                let generation = self.engine.reader.parse_generation(domain).await;
                if !generation.is_ok_and(|now| now >= crystalline_core::PARSE_GENERATION) {
                    self.skipped.lock().unwrap().push(json!({
                        "domain": name,
                        "reason": "a sync still compares it after an update",
                    }));
                }
            }
            sync::ReparseEnd::Failed(why) => self
                .lost
                .lock()
                .unwrap()
                .push(json!({ "domain": name, "error": why })),
        }
        Some(report)
    }

    /// A walk of `name` was not applied: the run's answer names it, and when
    /// another instance took the domain over, this instance stops hosting it
    /// at once.
    async fn not_applied(&self, name: &str, why: &str, host_lost: bool) {
        tracing::warn!("{why}");
        if host_lost {
            self.engine.lost_host(name);
        }
        self.lost
            .lock()
            .unwrap()
            .push(json!({ "domain": name, "error": why }));
    }

    /// This instance, when it claims: a walk applies only while it holds the
    /// domain's lock.
    fn walker(&self) -> Option<String> {
        self.collab.then(|| self.engine.instance_id.clone())
    }
}

#[cfg(test)]
mod env_secs_tests {
    use super::*;

    /// A seconds setting from the environment is held at 100 years, so the
    /// stale and heartbeat windows built from it never panic.
    #[test]
    fn a_huge_seconds_setting_is_held_and_its_window_never_panics() {
        assert_eq!(env_secs_from(None, 30), 30);
        assert_eq!(env_secs_from(Some("x"), 30), 30);
        assert_eq!(env_secs_from(Some("0"), 30), 30);
        assert_eq!(env_secs_from(Some("45"), 30), 45);
        for raw in ["300000000000", "9223372036854775807"] {
            let secs = env_secs_from(Some(raw), 30);
            assert_eq!(secs, crystalline_index::MAX_ENV_SECS, "{raw}");
            let stale_before = (time::now() - time::seconds(secs)).rfc3339();
            assert!(stale_before < time::now().rfc3339(), "{raw}");
            let fresh = (2 * secs).min(secs / 2);
            assert!(time::now().checked_sub(time::seconds(fresh)).is_some());
        }
    }
}

#[cfg(test)]
mod activity_tests {
    use super::*;

    #[test]
    fn activity_guard_registers_and_clears_on_drop() {
        let state = Arc::new(std::sync::Mutex::new(ActivityState::default()));
        let guard = ActivityState::begin(&state, "sync", Some("payments"));
        let snap = state.lock().unwrap().snapshot_json();
        assert_eq!(snap["now"][0]["kind"], "sync");
        assert_eq!(snap["now"][0]["domain"], "payments");
        assert!(snap["last"].is_null());

        drop(guard);
        let snap = state.lock().unwrap().snapshot_json();
        assert_eq!(snap["now"], serde_json::json!([]));
        assert_eq!(snap["last"]["kind"], "sync");
        assert_eq!(snap["last"]["domain"], "payments");
    }

    #[test]
    fn overlapping_activity_guards_clear_independently() {
        let state = Arc::new(std::sync::Mutex::new(ActivityState::default()));
        let sync = ActivityState::begin(&state, "sync", None);
        let embed = ActivityState::begin(&state, "embed", None);

        drop(sync);
        let snap = state.lock().unwrap().snapshot_json();
        assert_eq!(snap["now"].as_array().unwrap().len(), 1);
        assert_eq!(snap["now"][0]["kind"], "embed");
        assert_eq!(snap["last"]["kind"], "sync");
        drop(embed);
    }
}

#[cfg(test)]
mod context_rank_tests {
    use super::*;
    use crystalline_index::GraphEdge;

    /// A slice node with the given id and optional salience; the descriptive
    /// fields are filler that context ranking never reads.
    fn node(id: i64, salience: Option<f64>) -> GraphNode {
        GraphNode {
            id: EngramId(id),
            domain: "d".to_string(),
            permalink: format!("p{id}"),
            title: format!("t{id}"),
            engram_type: "engram".to_string(),
            salience,
            status: "current".to_string(),
            tags: Vec::new(),
            actor: String::new(),
            recorded_at: None,
        }
    }

    /// A relation edge between two ids; direction is irrelevant to the
    /// symmetric adjacency the ranker builds.
    fn edge(from: i64, to: i64) -> GraphEdge {
        GraphEdge {
            from: EngramId(from),
            to: EngramId(to),
            rel_type: "rel".to_string(),
            kind: EdgeKind::Relation,
        }
    }

    fn seeds(ids: &[i64]) -> HashSet<i64> {
        ids.iter().copied().collect()
    }

    /// S - A - C chain seeded at S: mass decays with graph distance from the
    /// seed, so the nearer node A outranks the farther node C.
    #[test]
    fn chain_decays_with_distance() {
        let slice = GraphSlice {
            nodes: vec![node(1, None), node(2, None), node(3, None)],
            edges: vec![edge(1, 2), edge(2, 3)],
        };
        let mass = context_rank(&slice, &seeds(&[1]));
        assert!(
            mass[&2] > mass[&3],
            "A ({}) should outrank C ({})",
            mass[&2],
            mass[&3]
        );
    }

    /// Two seeds both edge to A, one of them also to B: A draws teleport mass
    /// from both seeds while B draws from one, so connectivity beats distance.
    #[test]
    fn connectivity_beats_distance() {
        let slice = GraphSlice {
            nodes: vec![node(1, None), node(2, None), node(3, None), node(4, None)],
            edges: vec![edge(1, 3), edge(2, 3), edge(1, 4)],
        };
        let mass = context_rank(&slice, &seeds(&[1, 2]));
        assert!(
            mass[&3] > mass[&4],
            "A ({}) should outrank B ({})",
            mass[&3],
            mass[&4]
        );
    }

    /// The ranker is a pure function of its inputs: two runs over the same
    /// slice return byte-identical masses (exact f64 equality).
    #[test]
    fn repeat_calls_are_identical() {
        let slice = GraphSlice {
            nodes: vec![node(1, None), node(2, None), node(3, None)],
            edges: vec![edge(1, 2), edge(2, 3)],
        };
        let first = context_rank(&slice, &seeds(&[1]));
        let second = context_rank(&slice, &seeds(&[1]));
        assert_eq!(first, second);
    }

    /// A lone seed with no edges is a dangling node: its mass stays finite,
    /// never NaN, and concentrates on the seed itself.
    #[test]
    fn isolated_seed_is_finite() {
        let slice = GraphSlice {
            nodes: vec![node(1, None)],
            edges: vec![],
        };
        let mass = context_rank(&slice, &seeds(&[1]));
        let m = mass[&1];
        assert!(m.is_finite(), "mass must be finite, got {m}");
        assert!(!m.is_nan(), "mass must not be NaN");
        assert!(
            m > 0.99,
            "mass should concentrate on the lone seed, got {m}"
        );
    }

    /// Personalized PageRank conserves mass: the ranked masses sum to one.
    #[test]
    fn masses_sum_to_one() {
        let slice = GraphSlice {
            nodes: vec![node(1, None), node(2, None), node(3, None)],
            edges: vec![edge(1, 2), edge(2, 3)],
        };
        let mass = context_rank(&slice, &seeds(&[1]));
        let total: f64 = mass.values().sum();
        assert!(
            (total - 1.0).abs() < 1e-6,
            "masses should sum to 1, got {total}"
        );
    }

    /// The edge-collection SQL has no ORDER BY, so `slice.edges` order is not
    /// guaranteed identical across backends or calls. Node 3 here has two
    /// edges (one from each seed), so its inbound sum actually depends on
    /// accumulation order: reversing the edge Vec must still produce
    /// byte-identical masses (exact f64 equality).
    #[test]
    fn edge_order_does_not_change_masses() {
        let nodes = vec![node(1, None), node(2, None), node(3, None), node(4, None)];
        let edges = vec![edge(1, 3), edge(2, 3), edge(1, 4)];
        let forward = GraphSlice {
            nodes: nodes.clone(),
            edges: edges.clone(),
        };
        let mut reversed_edges = edges;
        reversed_edges.reverse();
        let reversed = GraphSlice {
            nodes,
            edges: reversed_edges,
        };
        let first = context_rank(&forward, &seeds(&[1, 2]));
        let second = context_rank(&reversed, &seeds(&[1, 2]));
        assert_eq!(first, second);
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;
    use crystalline_core::config::DomainEntry;
    use crystalline_index::TursoStore;

    /// An engine over an in-memory store whose config registers `domains`.
    async fn engine_with_domains(domains: &[&str]) -> Engine {
        let store = TursoStore::open_in_memory().await.unwrap();
        let mut config = GlobalConfig::default();
        for name in domains {
            config.domains.insert(
                (*name).to_string(),
                DomainEntry::file(format!("/roots/{name}")),
            );
        }
        Engine::new(Arc::new(StoreLock::new(store)), config, None, None)
    }

    /// The single-domain origin operations take a caller-supplied name, so an
    /// unregistered one must not leave a lock entry behind: the map is keyed by
    /// name and never pruned, so every unchecked name would be retained for the
    /// life of the process. The error is the same `UnknownDomain` the operation
    /// answered before the check moved ahead of the lock.
    #[tokio::test]
    async fn an_unregistered_name_never_gets_a_lock_entry() {
        let engine = engine_with_domains(&["known"]).await;

        let err = engine.origin_lock_registered("nope").unwrap_err();
        assert!(matches!(err, EngineError::UnknownDomain { .. }), "{err}");
        assert!(
            engine.origin_locks.lock().unwrap().is_empty(),
            "a failing name must not be retained"
        );

        // A registered name behaves exactly as before: one lazily created entry,
        // reused on the next call.
        let first = engine.origin_lock_registered("known").unwrap();
        let second = engine.origin_lock_registered("known").unwrap();
        assert!(Arc::ptr_eq(&first, &second), "the lock is created once");
        assert_eq!(engine.origin_locks.lock().unwrap().len(), 1);
    }

    /// A write into a name that is not registered any more is refused with
    /// the reason, whether or not it waited for a rename's pause: a rename
    /// that finished just before the write was counted leaves the name the
    /// write holds gone just the same.
    #[tokio::test]
    async fn a_write_into_a_name_renamed_meanwhile_is_refused_without_a_wait() {
        let engine = engine_with_domains(&["known"]).await;
        assert!(engine.enter_write("known").await.is_ok());
        match engine.enter_write("gone").await {
            Err(EngineError::Conflict(message)) => assert!(
                message.contains("'gone'") && message.contains("send it again"),
                "{message}"
            ),
            Err(other) => panic!("expected a conflict, got {other}"),
            Ok(_) => panic!("a write into a name nobody registers was counted"),
        }
    }

    /// Asks for the lock of `abs` before each missing folder above it is made,
    /// after each one and after the file itself, and wants one lock throughout.
    /// A writer makes the folders while it holds the lock, so a second writer
    /// asks in the middle of this, and a different answer there means two
    /// writers each holding a lock of their own over one file.
    async fn assert_one_lock_while_folders_appear(abs: &Path, stop: &Path) {
        let engine = engine_with_domains(&["known"]).await;
        let first = engine.write_lock(abs);
        let mut missing: Vec<&Path> = abs
            .ancestors()
            .skip(1)
            .take_while(|dir| *dir != stop)
            .collect();
        missing.reverse();
        assert!(missing.len() > 1, "more than one folder to make: {abs:?}");
        for dir in missing {
            std::fs::create_dir(dir).unwrap();
            assert!(
                Arc::ptr_eq(&first, &engine.write_lock(abs)),
                "making {dir:?} moved the lock of {abs:?}"
            );
        }
        std::fs::write(abs, "x").unwrap();
        assert!(
            Arc::ptr_eq(&first, &engine.write_lock(abs)),
            "writing {abs:?} moved its lock"
        );
        assert_eq!(engine.write_locks.lock().unwrap().len(), 1);
    }

    /// A temp folder as the system names it, on every platform: on Windows a
    /// canonical path carries the verbatim prefix this one lacks, and on macOS
    /// the temp folder stands behind the `/var` link. On Linux the two spellings
    /// are usually one, so the symlinked test below is the one that bites there.
    #[tokio::test]
    async fn a_lock_stays_one_lock_while_its_folders_appear() {
        let tmp = tempfile::tempdir().unwrap();
        assert_one_lock_while_folders_appear(&tmp.path().join("assets/a/b/x.png"), tmp.path())
            .await;
    }

    /// The same through a symlink above the missing folders, which is the shape
    /// that makes the raw and the canonical spelling differ on every Unix.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_lock_stays_one_lock_while_its_folders_appear_under_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let linked = tmp.path().join("linked");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        assert_one_lock_while_folders_appear(&linked.join("assets/a/b/x.png"), &linked).await;
    }

    /// A root written as a relative path resolves against the working folder
    /// from the first ask on, so it does not move either.
    #[tokio::test]
    async fn a_lock_on_a_relative_path_stays_one_lock_while_its_folders_appear() {
        let tmp = tempfile::Builder::new()
            .prefix(".lock-key-probe")
            .tempdir_in(".")
            .unwrap();
        let relative = Path::new(tmp.path().file_name().unwrap());
        assert_one_lock_while_folders_appear(&relative.join("assets/a/b/x.png"), relative).await;
    }

    /// Where the filesystem folds case, a folder on disk spelled differently
    /// from the path asked for still gives one lock before and after the file
    /// exists. Says so and returns where case does not fold.
    #[tokio::test]
    async fn a_lock_follows_the_folder_spelling_on_a_folding_filesystem() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("Assets")).unwrap();
        if !tmp.path().join("assets").exists() {
            eprintln!("skipped: {} is case-sensitive", tmp.path().display());
            return;
        }
        let engine = engine_with_domains(&["known"]).await;
        let lower = tmp.path().join("assets/x.png");
        let upper = tmp.path().join("Assets/x.png");
        let unborn = engine.write_lock(&lower);
        assert!(Arc::ptr_eq(&unborn, &engine.write_lock(&upper)));
        std::fs::write(&lower, "x").unwrap();
        assert!(Arc::ptr_eq(&unborn, &engine.write_lock(&lower)));
        assert!(Arc::ptr_eq(&unborn, &engine.write_lock(&upper)));
    }

    /// One lock per file, whoever asks for it.
    #[tokio::test]
    async fn one_file_has_one_write_lock() {
        let engine = engine_with_domains(&["known"]).await;
        let first = engine.write_lock(Path::new("/roots/known/alpha.md"));
        let second = engine.write_lock(Path::new("/roots/known/alpha.md"));
        assert!(Arc::ptr_eq(&first, &second), "the lock is created once");
        let other = engine.write_lock(Path::new("/roots/known/beta.md"));
        assert!(!Arc::ptr_eq(&first, &other), "and it is per file");
        assert_eq!(engine.write_locks.lock().unwrap().len(), 2);
    }

    /// Locks nobody holds are pruned once the map reaches its threshold, and
    /// the threshold moves with what is left.
    #[tokio::test]
    async fn unheld_write_locks_are_pruned() {
        let engine = engine_with_domains(&["known"]).await;
        let kept = engine.write_lock(Path::new("/roots/known/kept.md"));
        for n in 0..WRITE_LOCKS_PRUNE_AT * 3 {
            drop(engine.write_lock(Path::new(&format!("/roots/known/f{n}.md"))));
        }
        let len = engine.write_locks.lock().unwrap().len();
        assert!(
            len < WRITE_LOCKS_PRUNE_AT,
            "the map was pruned of the dropped locks, {len} left"
        );
        assert!(
            Arc::ptr_eq(&kept, &engine.write_lock(Path::new("/roots/known/kept.md"))),
            "a held lock survives every prune"
        );
    }

    /// A lock that is held, and one a writer waits on, both survive a prune and
    /// stay the lock a fresh lookup answers: pruning never splits a lock.
    #[tokio::test]
    async fn a_prune_keeps_held_and_awaited_write_locks() {
        let engine = Arc::new(engine_with_domains(&["known"]).await);
        let path = Path::new("/roots/known/busy.md");
        let held = engine.write_lock(path).lock_owned().await;
        let waiter = {
            let engine = engine.clone();
            tokio::spawn(async move {
                let lock = engine.write_lock(Path::new("/roots/known/busy.md"));
                let _guard = lock.lock().await;
            })
        };
        // The waiter has its `Arc` once it is parked on the mutex.
        while Arc::strong_count(&engine.write_lock(path)) < 4 {
            tokio::task::yield_now().await;
        }
        for n in 0..WRITE_LOCKS_PRUNE_AT * 2 {
            drop(engine.write_lock(Path::new(&format!("/roots/known/f{n}.md"))));
        }
        let again = engine.write_lock(path);
        assert!(
            again.try_lock().is_err(),
            "the lookup after the prune answers the held mutex"
        );
        drop(held);
        waiter.await.unwrap();
        assert!(
            again.try_lock().is_ok(),
            "and the waiter took and released it"
        );
    }

    /// Two spellings of one file share a lock, which is the point of keying on
    /// the canonical path: a domain registered through a symlink and the same
    /// domain registered at its real path are two strings for one file, and two
    /// locks over one file are no lock at all.
    #[cfg(unix)]
    #[tokio::test]
    async fn one_file_reached_two_ways_still_has_one_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("alpha.md"), "x").unwrap();
        let linked = tmp.path().join("linked");
        std::os::unix::fs::symlink(&root, &linked).unwrap();

        let engine = engine_with_domains(&["known"]).await;
        let direct = engine.write_lock(&root.join("alpha.md"));
        let through_link = engine.write_lock(&linked.join("alpha.md"));
        assert!(
            Arc::ptr_eq(&direct, &through_link),
            "the symlinked spelling resolves to the same file, so to the same lock"
        );
        // And a file that does not exist yet - a create - still resolves
        // through its folder, so the create and the first save of one engram
        // agree on the key.
        let unborn = engine.write_lock(&root.join("beta.md"));
        let unborn_linked = engine.write_lock(&linked.join("beta.md"));
        assert!(Arc::ptr_eq(&unborn, &unborn_linked));
        assert_eq!(engine.write_locks.lock().unwrap().len(), 2);
    }

    /// A file-domain engine over `root`, with whatever files were written into
    /// it already indexed.
    async fn file_engine(root: &Path) -> Arc<Engine> {
        let store = TursoStore::open_in_memory().await.unwrap();
        let mut config = GlobalConfig::default();
        config
            .domains
            .insert("eng".to_string(), DomainEntry::file(root));
        let engine = Arc::new(Engine::new(
            Arc::new(StoreLock::new(store)),
            config,
            None,
            None,
        ));
        engine.sync(None).await.unwrap();
        engine
    }

    /// An engram the sync cannot read is not skipped in silence: a WARN
    /// names the domain, the path and the cause.
    #[tokio::test]
    async fn an_unreadable_engram_is_logged_with_its_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(
            root.join("notes/good.md"),
            engram("Good", "notes/good", "Fine."),
        )
        .unwrap();
        std::fs::write(
            root.join("notes/broken.md"),
            "---\ntitle: [unclosed\ntype: engram\n---\n\nBody.\n",
        )
        .unwrap();
        let (lines, _guard) = crate::failure_watch::tests::capture();
        let engine = file_engine(&root).await;
        let synced = engine.sync(None).await.unwrap();
        assert!(
            synced.to_string().contains("notes/broken.md"),
            "the broken file is a failed one: {synced}"
        );
        let warns: Vec<String> = lines
            .take()
            .into_iter()
            .filter(|l| l.contains("WARN") && l.contains("engram could not be read"))
            .collect();
        // Two syncs, one line: the second sync finds the same file still
        // broken and says so at DEBUG only.
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert!(warns[0].contains("domain=eng"), "{warns:?}");
        assert!(warns[0].contains("path=notes/broken.md"), "{warns:?}");
        assert!(warns[0].contains("error="), "{warns:?}");
    }

    /// A file that was unreadable and is fixed is named once at INFO by the
    /// next full sync, and a later break of it warns again.
    #[tokio::test]
    async fn an_engram_readable_again_is_logged_at_info() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let broken = "---\ntitle: [unclosed\ntype: engram\n---\n\nBody.\n";
        std::fs::write(root.join("notes/broken.md"), broken).unwrap();
        let (lines, _guard) = crate::failure_watch::tests::capture();
        let engine = file_engine(&root).await;
        std::fs::write(
            root.join("notes/broken.md"),
            engram("Fixed", "notes/broken", "Fine now."),
        )
        .unwrap();
        engine.sync(None).await.unwrap();
        let taken = lines.take();
        let again: Vec<&String> = taken
            .iter()
            .filter(|l| l.contains("INFO") && l.contains("engram readable again"))
            .collect();
        assert_eq!(again.len(), 1, "{taken:?}");
        assert!(again[0].contains("domain=eng"), "{again:?}");
        assert!(again[0].contains("path=notes/broken.md"), "{again:?}");

        // A full sync after that says nothing more about it.
        engine.sync(None).await.unwrap();
        assert!(
            !lines.take().iter().any(|l| l.contains("readable again")),
            "one line per recovery"
        );

        // Broken again: a new run, a new WARN.
        std::fs::write(root.join("notes/broken.md"), broken).unwrap();
        engine.sync(None).await.unwrap();
        assert_eq!(
            lines
                .take()
                .iter()
                .filter(|l| l.contains("WARN") && l.contains("engram could not be read"))
                .count(),
            1
        );
    }

    /// A broken file that is deleted is not called readable again: the next
    /// full sync says it is gone.
    #[tokio::test]
    async fn a_deleted_unreadable_engram_is_gone_not_readable_again() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(
            root.join("notes/broken.md"),
            "---\ntitle: [unclosed\ntype: engram\n---\n\nBody.\n",
        )
        .unwrap();
        let (lines, _guard) = crate::failure_watch::tests::capture();
        let engine = file_engine(&root).await;
        std::fs::remove_file(root.join("notes/broken.md")).unwrap();
        engine.sync(None).await.unwrap();
        let taken = lines.take();
        assert!(
            !taken.iter().any(|l| l.contains("readable again")),
            "{taken:?}"
        );
        let gone: Vec<&String> = taken
            .iter()
            .filter(|l| l.contains("INFO") && l.contains("unreadable engram gone"))
            .collect();
        assert_eq!(gone.len(), 1, "{taken:?}");
        assert!(gone[0].contains("domain=eng"), "{gone:?}");
        assert!(gone[0].contains("path=notes/broken.md"), "{gone:?}");
        assert_eq!(engine.unreadable_engrams.failing(), 0);
    }

    /// A removed domain leaves no unreadable file behind.
    #[tokio::test]
    async fn forgetting_a_domain_drops_its_unreadable_engrams() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(
            root.join("notes/broken.md"),
            "---\ntitle: [unclosed\ntype: engram\n---\n\nBody.\n",
        )
        .unwrap();
        let engine = file_engine(&root).await;
        assert_eq!(engine.unreadable_engrams.failing(), 1);
        engine.forget_domain("eng");
        assert_eq!(engine.unreadable_engrams.failing(), 0);
    }

    /// Of two walks that overlap, the one that began later has seen more, also
    /// when the other one ends after it.
    #[tokio::test]
    async fn a_count_is_kept_for_the_registered_folder_and_the_latest_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        let engine = file_engine(&root).await;
        let count = |name: &str| engine.last_walk_count(name, &root).map(|(n, _)| n);

        let slow = Instant::now();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let quick = Instant::now();
        engine.note_walk_count("eng", &root, quick, 2);
        let (_, at) = engine.last_walk_count("eng", &root).unwrap();
        engine.note_walk_count("eng", &root, slow, 1);
        assert_eq!(engine.last_walk_count("eng", &root), Some((2, at)));

        let later = Instant::now();
        engine.note_walk_count("eng", &tmp.path().join("old"), later, 7);
        engine.note_walk_count("gone", &root, later, 7);
        assert_eq!(count("eng"), Some(2), "a walk of another folder");
        assert_eq!(count("gone"), None, "no such domain");
        engine.note_walk_count("eng", &root, later, 3);
        assert_eq!(count("eng"), Some(3));
    }

    /// A domain whose saved origin state cannot be read is missing from the
    /// status block. The log says so, once and not at every status. A domain
    /// that has no state yet, or whose state is with another instance, is
    /// missing too, but that is no failure, and no recovery either.
    #[tokio::test]
    async fn an_origin_state_the_status_cannot_read_is_logged_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        let mut entry = DomainEntry::file(&root);
        entry.origin = Some(crystalline_core::config::OriginConfig {
            repo: "acme/kb".to_string(),
            path: None,
            branch: None,
            poll_secs: None,
        });
        let mut config = GlobalConfig::default();
        config.domains.insert("eng".to_string(), entry);
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(Arc::new(StoreLock::new(store)), config, None, None)
            .with_origins_dir(tmp.path().join("origins"))
            .with_token_store_dir(tmp.path().join("token"));
        let state_dir = engine.origin_state_dir("eng").unwrap();
        std::fs::create_dir_all(&state_dir).unwrap();
        let (lines, _guard) = crate::failure_watch::tests::capture();
        let logged = |level: &str| {
            lines
                .take()
                .into_iter()
                .filter(|l| l.contains(level) && l.contains("origin state read"))
                .collect::<Vec<_>>()
        };
        let block = engine.origins_status_block().await;
        assert_eq!(block["domains"], json!([]), "{block}");
        assert_eq!(logged(""), Vec::<String>::new(), "there is no state yet");

        std::fs::write(state_dir.join("state.json"), "not json").unwrap();
        for expected in [1, 0, 0] {
            let block = engine.origins_status_block().await;
            assert_eq!(block["domains"], json!([]), "{block}");
            let warned = logged("WARN");
            assert_eq!(warned.len(), expected, "{warned:?}");
            for line in warned {
                assert!(
                    line.contains("eng") && line.contains("state.json"),
                    "{line}"
                );
            }
        }

        std::fs::remove_file(state_dir.join("state.json")).unwrap();
        engine.origins_status_block().await;
        assert_eq!(logged(""), Vec::<String>::new(), "nothing was read");

        crystalline_remote::state::OriginState::new("acme/kb", "main")
            .save(&state_dir)
            .unwrap();
        let block = engine.origins_status_block().await;
        assert_eq!(block["domains"][0]["domain"], "eng", "{block}");
        assert_eq!(logged("INFO").len(), 1, "it says that it can read again");
    }

    /// A heartbeat that finds its lock taken names who holds it now and
    /// which instance lost it.
    #[tokio::test]
    async fn a_lost_host_lock_names_the_holder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), engram("A", "a", "Body.")).unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        let mut config = GlobalConfig::default();
        config
            .domains
            .insert("eng".to_string(), DomainEntry::file(&root));
        let engine = Engine::new(Arc::new(StoreLock::new(store)), config, None, None)
            .with_instance_id("inst-a".to_string());
        engine.sync(None).await.unwrap();
        assert!(engine.hosted.read().unwrap().contains_key("eng"));
        {
            let store = engine.store.lock().await;
            let id = store.domain_id("eng").await.unwrap().unwrap();
            let beat = now_offset().rfc3339();
            store
                .claim_domain_host(id, "inst-b", "beta", &beat, &beat, true)
                .await
                .unwrap();
        }
        let (lines, _guard) = crate::failure_watch::tests::capture();
        engine.renew_hosts().await;
        let lost: Vec<String> = lines
            .take()
            .into_iter()
            .filter(|l| l.contains("WARN") && l.contains("lost the host lock"))
            .collect();
        assert_eq!(lost.len(), 1, "{lost:?}");
        assert!(lost[0].contains("domain=eng"), "{lost:?}");
        assert!(lost[0].contains("holder=beta"), "{lost:?}");
        assert!(lost[0].contains("instance=inst-a"), "{lost:?}");
        assert!(!engine.hosted.read().unwrap().contains_key("eng"));
    }

    /// An engram renamed only by letter case keeps its text and ends up with
    /// the new spelling, on a case-sensitive and a case-insensitive disk alike.
    #[tokio::test]
    async fn an_engram_moved_only_by_letter_case_keeps_its_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let text = engram("Gamma", "notes/gamma", "The body.");
        std::fs::write(root.join("notes/gamma.md"), &text).unwrap();
        let engine = file_engine(&root).await;
        engine
            .move_engram(
                &MoveParams {
                    identifier: "notes/gamma".to_string(),
                    domain: "eng".to_string(),
                    destination: "notes/Gamma".to_string(),
                    destination_domain: None,
                    permalink: Some("keep".to_string()),
                    update_links: None,
                },
                &crate::scope::Scope::Unrestricted,
            )
            .await
            .unwrap();
        let names: Vec<String> = std::fs::read_dir(root.join("notes"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.to_lowercase().starts_with("gamma"))
            .collect();
        assert_eq!(names, ["Gamma.md"]);
        let kept = std::fs::read_to_string(root.join("notes/Gamma.md")).unwrap();
        assert!(kept.contains("The body."), "{kept}");
    }

    /// The same move with the default permalink, which follows the path. A
    /// permalink is folded to lower case, so it stays `notes/gamma`; the
    /// file keeps its body under the new spelling, and the index finds the
    /// engram at the new path.
    #[tokio::test]
    async fn an_engram_moved_only_by_letter_case_follows_its_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let text = engram("Gamma", "notes/gamma", "The body.");
        std::fs::write(root.join("notes/gamma.md"), &text).unwrap();
        let engine = file_engine(&root).await;
        let moved = engine
            .move_engram(
                &MoveParams {
                    identifier: "notes/gamma".to_string(),
                    domain: "eng".to_string(),
                    destination: "notes/Gamma".to_string(),
                    destination_domain: None,
                    permalink: None,
                    update_links: None,
                },
                &crate::scope::Scope::Unrestricted,
            )
            .await
            .unwrap();
        assert_eq!(moved["to"]["path"], "notes/Gamma.md", "{moved}");
        assert_eq!(moved["to"]["permalink"], "notes/gamma", "{moved}");
        let names: Vec<String> = std::fs::read_dir(root.join("notes"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.to_lowercase().starts_with("gamma"))
            .collect();
        assert_eq!(names, ["Gamma.md"]);
        let kept = std::fs::read_to_string(root.join("notes/Gamma.md")).unwrap();
        assert!(kept.contains("The body."), "{kept}");
        assert!(kept.contains("permalink: notes/gamma\n"), "{kept}");
        let found = engine
            .store
            .lock()
            .await
            .find_engram("eng", "notes/gamma")
            .await
            .unwrap()
            .expect("the engram is indexed");
        assert_eq!(found.path, "notes/Gamma.md");
    }

    /// The markdown of a minimal engram, for the tests below.
    fn engram(title: &str, permalink: &str, body: &str) -> String {
        format!(
            "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n{body}\n"
        )
    }

    /// An agent's `timeframe` far beyond any engram's age lists everything
    /// instead of failing: the window stops at the earliest date the calendar
    /// holds, and a number of years too large to count in days stops there
    /// too.
    #[tokio::test]
    async fn huge_timeframe_saturates() {
        let earliest = time::today_utc().saturating_sub_days(i64::MAX).ymd();
        let cutoff = timeframe_cutoff("20000y").expect("a cutoff");
        let year: i64 = cutoff.rsplitn(3, '-').nth(2).unwrap().parse().unwrap();
        assert!(
            year <= -9999,
            "20000 years back, or the earliest date: {cutoff}"
        );
        assert_eq!(
            timeframe_cutoff("30000000000000000y").as_deref(),
            Some(earliest.as_str()),
            "a window too long to count in days holds at the earliest date"
        );
        assert_eq!(
            timeframe_cutoff(&format!("{}h", i64::MAX)).as_deref(),
            Some(earliest.as_str())
        );
        // A unit with no number does not read, and falls back to a week.
        let week = time::today_utc().saturating_sub_days(7).ymd();
        for spec in ["h", "w", "m", "y"] {
            assert_eq!(
                timeframe_cutoff(spec).as_deref(),
                Some(week.as_str()),
                "{spec}"
            );
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("alpha.md"), engram("Alpha", "alpha", "The body.")).unwrap();
        let engine = file_engine(&root).await;
        for timeframe in ["20000y", "30000000000000000y"] {
            let recent = engine
                .recent_activity(
                    &RecentParams {
                        domains: Vec::new(),
                        timeframe: Some(timeframe.to_string()),
                        types: Vec::new(),
                    },
                    &crate::scope::Scope::Unrestricted,
                )
                .await
                .unwrap();
            assert_eq!(recent["count"], 1, "{timeframe}: {recent}");
            assert_eq!(recent["timeframe"], timeframe);
        }
    }

    /// A create checks that the permalink is free *inside* the file's lock, so
    /// two creates of one title cannot both find it free.
    ///
    /// Unlocked, the second create writes over the first's body and answers
    /// "created" rather than the conflict that says the name was taken - the
    /// worse half of the pair, because the caller is told it succeeded. Driven
    /// the same way as the save test: the lock is held from outside while the
    /// create is in flight, the engram it is about to claim is landed and
    /// indexed underneath it, and the create must then refuse.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_create_checks_the_permalink_is_free_inside_the_file_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        let engine = file_engine(&root).await;

        let abs = root.join("beta.md");
        let lock = engine.write_lock(&abs);
        let held = lock.lock().await;

        let creator = engine.clone();
        let task = tokio::spawn(async move {
            creator
                .write_engram(&WriteParams {
                    path: None,
                    base64: None,
                    domain: "eng".to_string(),
                    title: "Beta".to_string(),
                    content: Some("Mine.".to_string()),
                    folder: None,
                    engram_type: None,
                    tags: Vec::new(),
                    status: None,
                    metadata: None,
                    overwrite: false,
                    share_link: None,
                    model: None,
                    expected_checksum: None,
                })
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !task.is_finished(),
            "the create must be waiting on the file lock, not already past its existence check"
        );

        // The other writer got there first: the file lands and is indexed while
        // this create is blocked.
        let theirs = engram("Beta", "beta", "Theirs.");
        std::fs::write(&abs, &theirs).unwrap();
        engine.sync(None).await.unwrap();
        drop(held);

        match task.await.unwrap() {
            Err(EngineError::Conflict(message)) => assert!(
                message.contains("already exists"),
                "the conflict says the name was taken: {message}"
            ),
            other => panic!("the create claimed a permalink that was already gone: {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            theirs,
            "and the other writer's engram is untouched"
        );
    }

    /// An edit reads, applies and writes inside the file's lock, so a
    /// concurrent write is built on rather than dropped.
    ///
    /// This edit carries no `expected_checksum`, which is still legal - last
    /// write wins, and serializing is the entire guarantee: what must not
    /// happen is the edit computing from text that has already been replaced
    /// and then writing that computation over the replacement. Here the other
    /// writer's line lands while the edit is blocked, and both lines have to
    /// survive.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_edit_reads_and_writes_inside_the_file_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("alpha.md"), engram("Alpha", "alpha", "The body.")).unwrap();
        let engine = file_engine(&root).await;

        let abs = root.join("alpha.md");
        let lock = engine.write_lock(&abs);
        let held = lock.lock().await;

        let editor = engine.clone();
        let task = tokio::spawn(async move {
            let params: EditParams = serde_json::from_value(json!({
                "identifier": "alpha",
                "domain": "eng",
                "operation": "append",
                "content": "From the agent.\n",
            }))
            .unwrap();
            editor.edit_engram(&params).await
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !task.is_finished(),
            "the edit must be waiting on the file lock, not already holding stale text"
        );

        // The other writer's change lands while the edit is blocked.
        std::fs::write(
            &abs,
            engram("Alpha", "alpha", "The body.\n\nFrom the browser."),
        )
        .unwrap();
        drop(held);

        task.await.unwrap().expect("the edit applies");
        let final_text = std::fs::read_to_string(&abs).unwrap();
        assert!(
            final_text.contains("From the browser."),
            "the concurrent write must not be silently dropped: {final_text}"
        );
        assert!(
            final_text.contains("From the agent."),
            "and the edit still applied, on top of it: {final_text}"
        );
    }

    /// A move rewrites a linking engram inside that file's lock, so an edit
    /// that lands on the linker while the move runs is built on, not dropped.
    ///
    /// The lock on `beta` is held from outside, so the move has moved `alpha`
    /// and now waits to rewrite the link in `beta`. Another writer changes
    /// `beta` in that window. Both the rewritten link and that change have to
    /// be in `beta` afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_relink_waits_for_the_linkers_write_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("alpha.md"),
            engram("Alpha", "alpha", "The target."),
        )
        .unwrap();
        std::fs::write(
            root.join("beta.md"),
            engram("Beta", "beta", "See [[alpha]]."),
        )
        .unwrap();
        let engine = file_engine(&root).await;

        let abs = root.join("beta.md");
        let lock = engine.write_lock(&abs);
        let held = lock.lock().await;

        let mover = engine.clone();
        let task = tokio::spawn(async move {
            mover
                .move_engram(
                    &MoveParams {
                        identifier: "alpha".to_string(),
                        domain: "eng".to_string(),
                        destination: "gamma.md".to_string(),
                        destination_domain: None,
                        permalink: None,
                        update_links: None,
                    },
                    &crate::scope::Scope::Unrestricted,
                )
                .await
        });

        // Waited for, not slept on: a task waiting on the lock holds a clone
        // of its `Arc` (`lock_owned`), so a third count means the move has
        // reached the linker's lock. Before the fix the move never waits
        // there and finishes instead.
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while Arc::strong_count(&lock) < 3 && !task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the move reaches the linker's lock or finishes");
        assert!(
            !task.is_finished(),
            "the move must be waiting on the linker's file lock, not already past its rewrite"
        );
        assert!(root.join("gamma.md").is_file(), "alpha has moved");
        assert!(
            std::fs::read_to_string(&abs)
                .unwrap()
                .contains("See [[alpha]]."),
            "and beta is not rewritten yet"
        );

        // The other writer's change lands while the move is blocked, after
        // the move reached the lock: a move that read beta before taking the
        // lock would write this change away.
        std::fs::write(
            &abs,
            engram("Beta", "beta", "See [[alpha]].\n\nFrom the browser."),
        )
        .unwrap();
        drop(held);

        let receipt = task.await.unwrap().expect("the move lands");
        assert_eq!(receipt["links_rewritten"], 1, "{receipt}");
        let final_text = std::fs::read_to_string(&abs).unwrap();
        assert!(
            final_text.contains("See [[gamma]]."),
            "the link follows the move: {final_text}"
        );
        assert!(
            final_text.contains("From the browser."),
            "and the concurrent write is not dropped: {final_text}"
        );
    }

    /// A move reads, writes and removes the moved engram inside its file's
    /// lock, so an edit of the source that lands while the move runs moves
    /// with it rather than being lost or bringing the source back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_move_reads_and_removes_its_source_inside_the_file_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("alpha.md"),
            engram("Alpha", "alpha", "The target."),
        )
        .unwrap();
        let engine = file_engine(&root).await;

        let abs = root.join("alpha.md");
        let lock = engine.write_lock(&abs);
        let held = lock.lock().await;
        let mover = engine.clone();
        let task = tokio::spawn(async move {
            mover
                .move_engram(
                    &MoveParams {
                        identifier: "alpha".to_string(),
                        domain: "eng".to_string(),
                        destination: "gamma.md".to_string(),
                        destination_domain: None,
                        permalink: None,
                        update_links: None,
                    },
                    &crate::scope::Scope::Unrestricted,
                )
                .await
        });
        // The move holds a clone of the lock's `Arc` while it waits for it.
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while Arc::strong_count(&lock) < 3 && !task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the move reaches alpha's lock or finishes");
        assert!(!task.is_finished(), "the move waits for alpha's lock");

        // An edit lands in alpha while the move waits.
        std::fs::write(
            &abs,
            engram("Alpha", "alpha", "The target.\n\nEdited meanwhile."),
        )
        .unwrap();
        drop(held);

        task.await.unwrap().expect("the move lands");
        assert!(!abs.exists(), "the source is gone");
        let moved = std::fs::read_to_string(root.join("gamma.md")).unwrap();
        assert!(
            moved.contains("Edited meanwhile."),
            "the edit moved with the engram: {moved}"
        );
    }

    /// A move onto the MANIFEST is screened against the text it writes. The
    /// screens run before the move takes its locks, so the text they read can
    /// change before the move reads it again under the locks. Here alpha is
    /// switched-off text when the move screens it and says `reflection: on`
    /// by the time the move holds its lock; reflections/ holds an engram, so
    /// switching on is refused, and the move must refuse too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_move_onto_the_manifest_screens_the_text_it_read_under_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(root.join("reflections")).unwrap();
        std::fs::write(root.join("alpha.md"), engram("Alpha", "alpha", "Routing.")).unwrap();
        std::fs::write(
            root.join("reflections/held.md"),
            engram("Held", "reflections/held", "An engram in the way."),
        )
        .unwrap();
        let engine = file_engine(&root).await;

        let abs = root.join("alpha.md");
        let lock = engine.write_lock(&abs);
        let held = lock.lock().await;
        let mover = engine.clone();
        let task = tokio::spawn(async move {
            mover
                .move_engram(
                    &MoveParams {
                        identifier: "alpha".to_string(),
                        domain: "eng".to_string(),
                        destination: "MANIFEST.md".to_string(),
                        destination_domain: None,
                        permalink: None,
                        update_links: None,
                    },
                    &crate::scope::Scope::Unrestricted,
                )
                .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while Arc::strong_count(&lock) < 3 && !task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the move reaches alpha's lock or finishes");
        assert!(!task.is_finished(), "the move waits for alpha's lock");

        std::fs::write(
            &abs,
            engram("Alpha", "alpha", "Routing.").replacen("---\n\n", "reflection: on\n---\n\n", 1),
        )
        .unwrap();
        drop(held);

        let err = task
            .await
            .unwrap()
            .expect_err("the switch-on text is screened");
        assert!(err.to_string().contains("reflections/"), "{err}");
        assert!(abs.exists(), "nothing moved");
        assert!(!root.join("MANIFEST.md").exists(), "nothing landed");
    }

    /// Two moves of engrams that link each other's address, run at once, leave
    /// no link to an old address behind and no old file in place.
    ///
    /// alpha links beta. With alpha's lock held from outside, move A (alpha to
    /// gamma) queues on it. Move B (beta to delta) then either queues behind A
    /// on the process's move lock, or, without that lock, gathers `alpha.md`
    /// as its linker, moves beta and queues on alpha's lock too, to find the
    /// file gone once A has moved it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn crossing_moves_leave_no_link_to_an_old_address() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("alpha.md"),
            engram("Alpha", "alpha", "See [[beta]]."),
        )
        .unwrap();
        std::fs::write(
            root.join("beta.md"),
            engram("Beta", "beta", "The other one."),
        )
        .unwrap();
        let engine = file_engine(&root).await;
        let mv = |engine: Arc<Engine>, from: &'static str, to: &'static str| {
            tokio::spawn(async move {
                engine
                    .move_engram(
                        &MoveParams {
                            identifier: from.to_string(),
                            domain: "eng".to_string(),
                            destination: to.to_string(),
                            destination_domain: None,
                            permalink: None,
                            update_links: None,
                        },
                        &crate::scope::Scope::Unrestricted,
                    )
                    .await
            })
        };

        let lock = engine.write_lock(&root.join("alpha.md"));
        let held = lock.lock().await;
        let a = mv(engine.clone(), "alpha", "gamma.md");
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while Arc::strong_count(&lock) < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("move A queues on alpha's lock");
        let b = mv(engine.clone(), "beta", "delta.md");
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while Arc::strong_count(&lock) < 4 && engine.moves_waiting() < 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("move B queues behind move A");
        drop(held);

        a.await.unwrap().expect("move A lands");
        b.await.unwrap().expect("move B lands");
        assert!(!root.join("alpha.md").exists(), "alpha.md is gone");
        assert!(!root.join("beta.md").exists(), "beta.md is gone");
        let gamma = std::fs::read_to_string(root.join("gamma.md")).unwrap();
        assert!(
            gamma.contains("See [[delta]]."),
            "the link follows beta to its new address: {gamma}"
        );
    }

    /// A save reports where the engram answers *after* it landed, which is not
    /// always where it was addressed: the document is written verbatim, so an
    /// author may have edited the `permalink` line in it, and the index takes
    /// the permalink from the file. A receipt naming the old address would send
    /// the caller to a permalink nothing resolves.
    #[tokio::test]
    async fn a_save_that_renames_reports_the_new_permalink() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        let original = engram("Alpha", "alpha", "The body.");
        std::fs::write(root.join("alpha.md"), &original).unwrap();
        let engine = file_engine(&root).await;

        let renamed = original.replace("permalink: alpha", "permalink: renamed");
        let receipt = engine
            .save_engram(
                &SaveParams {
                    domain: "eng".to_string(),
                    identifier: "alpha".to_string(),
                    content: renamed.clone(),
                    expected_checksum: sha256_hex(original.as_bytes()),
                },
                &crate::scope::Scope::Unrestricted,
            )
            .await
            .unwrap();
        assert_eq!(
            receipt["permalink"], "renamed",
            "the receipt names where the engram now answers"
        );
        assert_eq!(receipt["path"], "alpha.md", "the file did not move");
        assert_eq!(
            std::fs::read_to_string(root.join("alpha.md")).unwrap(),
            renamed,
            "and the bytes are the author's own"
        );

        // An ordinary save still reports the address it was given.
        let plain = renamed.replace("The body.", "A sharper body.");
        let receipt = engine
            .save_engram(
                &SaveParams {
                    domain: "eng".to_string(),
                    identifier: "renamed".to_string(),
                    content: plain.clone(),
                    expected_checksum: sha256_hex(renamed.as_bytes()),
                },
                &crate::scope::Scope::Unrestricted,
            )
            .await
            .unwrap();
        assert_eq!(receipt["permalink"], "renamed");
    }

    /// A save reads the file it is comparing against *inside* the per-file
    /// lock, which is what makes `If-Match` mean anything when two saves of one
    /// engram arrive together.
    ///
    /// Asserted by holding the lock from outside and rewriting the file while
    /// the save is blocked on it, which is exactly what a first writer does.
    /// A save that read and hashed before taking the lock would have compared
    /// against the original bytes, found its token fresh and overwritten the
    /// other author's work; a save that reads inside sees the new bytes and
    /// refuses. Two properties are checked, and the pair is what pins the
    /// order: that the save cannot finish while the lock is held, and that it
    /// then fails against the text that landed in the meantime. Driving it
    /// through two concurrent HTTP saves instead would prove nothing - the
    /// request round trip is long enough that they serialize by themselves,
    /// whether or not anything holds them apart.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_save_compares_inside_the_file_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        let original = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\nThe original.\n";
        std::fs::write(root.join("alpha.md"), original).unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        let mut config = GlobalConfig::default();
        config
            .domains
            .insert("eng".to_string(), DomainEntry::file(&root));
        let engine = Arc::new(Engine::new(
            Arc::new(StoreLock::new(store)),
            config,
            None,
            None,
        ));
        engine.sync(None).await.unwrap();

        let abs = root.join("alpha.md");
        let lock = engine.write_lock(&abs);
        let held = lock.lock().await;

        let saver = engine.clone();
        let mine = original.replace("The original.", "Mine.");
        let expected = sha256_hex(original.as_bytes());
        let task = tokio::spawn(async move {
            saver
                .save_engram(
                    &SaveParams {
                        domain: "eng".to_string(),
                        identifier: "alpha".to_string(),
                        content: mine,
                        expected_checksum: expected,
                    },
                    &crate::scope::Scope::Unrestricted,
                )
                .await
        });

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !task.is_finished(),
            "the save must be waiting on the file lock, not already past its comparison"
        );

        // What the other writer did while this save was blocked.
        let theirs = original.replace("The original.", "Theirs.");
        std::fs::write(&abs, &theirs).unwrap();
        drop(held);

        let outcome = task.await.unwrap();
        match outcome {
            Err(EngineError::Conflict(message)) => assert!(
                message.starts_with("stale edit"),
                "the conflict speaks the shared wording: {message}"
            ),
            other => panic!("the save compared against bytes that were already gone: {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            theirs,
            "and the other writer's version is still the one on disk"
        );
    }
}

#[cfg(test)]
mod attachment_carry_tests {
    use super::*;

    fn candidates() -> Vec<String> {
        vec![
            "assets/shot.png".to_string(),
            "assets/notes/deck.pptx".to_string(),
        ]
    }

    /// The safe default is structural: whatever went wrong while counting
    /// referents, every candidate comes back shared, which copies it and
    /// leaves the source copy in place. An error must never point in the
    /// deleting direction.
    #[test]
    fn a_counting_failure_resolves_to_shared() {
        let candidates = candidates();
        for failure in [
            EngineError::Invalid("broken".into()),
            EngineError::NotFound("gone".into()),
            EngineError::Conflict("busy".into()),
        ] {
            let resolved = resolve_shared(Err(failure), &candidates);
            assert_eq!(
                resolved,
                candidates.iter().cloned().collect::<HashSet<String>>(),
                "a failure to count has to read as 'still in use'"
            );
        }
    }

    /// And a successful count is passed through exactly, so the safe default
    /// costs nothing when the counting worked.
    #[test]
    fn a_successful_count_passes_through() {
        let candidates = candidates();
        let counted: HashSet<String> = std::iter::once(candidates[0].clone()).collect();
        assert_eq!(resolve_shared(Ok(counted.clone()), &candidates), counted);
        assert!(resolve_shared(Ok(HashSet::new()), &candidates).is_empty());
    }

    #[test]
    fn the_screen_matches_every_spelling_of_a_reference() {
        assert_eq!(asset_tail("assets/shot.png"), "shot.png");
        assert_eq!(asset_tail("assets/notes/deck.pptx"), "notes/deck.pptx");
        // A claim may name the folder in another case; the part below it is
        // what both spellings share, which is why the screen tests that.
        assert!("analyzes: Assets/shot.png".contains(asset_tail("assets/shot.png")));
        assert!("![x](./assets/shot.png#right)".contains(asset_tail("assets/shot.png")));
    }
}

#[cfg(test)]
mod receipt_permalink_tests {
    use super::*;

    /// The address the index answers with is the one the receipt names: that
    /// read-back is the whole point of asking, so a hit must pass through.
    #[test]
    fn the_address_the_index_answers_with_is_the_one_reported() {
        assert_eq!(
            receipt_permalink(Ok(Some("notes/moved".to_string())), "notes/old".to_string()),
            "notes/moved"
        );
    }

    /// No row for the path (the write is committed, the index has not caught
    /// up) falls back to the name the caller already knows.
    #[test]
    fn a_missing_row_falls_back_to_the_known_name() {
        assert_eq!(
            receipt_permalink(Ok(None), "notes/old".to_string()),
            "notes/old"
        );
    }

    /// And the case this function exists for: the lookup itself failed. The
    /// write it decorates is already committed on disk and in the index, so
    /// the failure can only cost the receipt its freshest address, never turn
    /// a done write into a reported error.
    #[test]
    fn a_lookup_failure_falls_back_rather_than_failing_a_committed_write() {
        for failure in [
            EngineError::Internal("the database went away".into()),
            EngineError::Invalid("broken".into()),
            EngineError::Conflict("busy".into()),
        ] {
            assert_eq!(
                receipt_permalink(Err(failure), "notes/old".to_string()),
                "notes/old",
                "a receipt lookup must never fail the write it describes"
            );
        }
    }
}

#[cfg(test)]
mod share_actor_tests {
    use super::*;
    use crystalline_core::config::GitHubConfig;
    use crystalline_index::TursoStore;
    use crystalline_remote::TokenIdentity;

    /// An engine whose credentials live in a tempdir file store, never the
    /// developer's real keychain, with no injected provider: the point of these
    /// tests is the credential resolution the override would short-circuit.
    async fn credential_engine(tmp: &tempfile::TempDir, mode: Option<&str>) -> Engine {
        let store = TursoStore::open_in_memory().await.unwrap();
        let tokens = tmp.path().join("tokens");
        std::fs::create_dir_all(&tokens).unwrap();
        let config = GlobalConfig {
            github: Some(GitHubConfig {
                enabled: Some(true),
                share_identity: mode.map(str::to_string),
                ..GitHubConfig::default()
            }),
            ..GlobalConfig::default()
        };
        Engine::new(
            Arc::new(StoreLock::new(store)),
            config,
            None,
            Some(tmp.path().join("config.yaml")),
        )
        .with_token_store_dir(tokens)
    }

    /// Writes a token for `identity` exactly where the file-backed store reads
    /// it from, standing in for a `connect` that landed.
    fn write_token(dir: &std::path::Path, identity: &TokenIdentity, user: &str) {
        TokenStore::file_fallback_for(identity, dir)
            .unwrap()
            .save(&StoredToken {
                access_token: format!("{user}-secret"),
                host: "github.com".to_string(),
                user: user.to_string(),
                created_at: crystalline_core::time::now(),
                refresh_token: None,
                expires_at: None,
                refresh_expires_at: None,
            })
            .unwrap();
    }

    fn personal(name: &str) -> TokenIdentity {
        TokenIdentity::Personal(name.to_string())
    }

    /// Env > Vault for tokens: the instance token from the environment wins
    /// while the vault holds one, and a person's token, which the
    /// environment never carries, comes from the vault. Nothing lands in the
    /// state folder.
    #[tokio::test]
    async fn env_instance_token_wins_over_a_vault_row() {
        use crate::test_vault::{guard, install_memory, key};
        let _guard = guard();
        let vault = install_memory(key(7));
        let tmp = tempfile::tempdir().unwrap();
        let origins = tmp.path().join("origins");
        let token = |user: &str| StoredToken {
            access_token: format!("{user}-secret"),
            host: "github.com".to_string(),
            user: user.to_string(),
            created_at: crystalline_core::time::now(),
            refresh_token: None,
            expires_at: None,
            refresh_expires_at: None,
        };
        TokenStore::save_resolving_for(
            &TokenIdentity::Instance,
            None,
            &origins,
            &token("vault-gh"),
        )
        .unwrap();
        TokenStore::save_resolving_for(&personal("alice"), None, &origins, &token("alice-gh"))
            .unwrap();
        assert!(vault.has("github"));
        let overlay = EnvOverlay::from_vars([(
            "CRYSTALLINE_GITHUB_TOKEN".to_string(),
            "ghp_from_env".to_string(),
        )])
        .unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap())),
            GlobalConfig::default(),
            None,
            Some(tmp.path().join("config.yaml")),
        )
        .with_env_overlay(overlay)
        .with_origins_dir(origins.clone());

        let (store, token) = engine.github_credential(None).unwrap();
        assert_eq!(store.kind(), "environment");
        assert_eq!(token.unwrap().access_token, "ghp_from_env");
        let (store, token) = engine
            .github_credential_for(&personal("alice"), None)
            .unwrap();
        assert_eq!(store.kind(), "vault");
        assert_eq!(token.unwrap().user, "alice-gh");
        assert!(!origins.exists(), "nothing was written to the state folder");
    }

    /// A [`ConnectAuth`] that validates any token as one fixed login and has
    /// no device path: enough to drive a personal connect with no network,
    /// and no keychain, behind it.
    struct AcceptingAuth(&'static str);

    #[async_trait::async_trait]
    impl ConnectAuth for AcceptingAuth {
        async fn start_device_flow(
            &self,
            _auth_base: &str,
            _client_id: &str,
        ) -> std::result::Result<crystalline_remote::DeviceFlowStart, RemoteError> {
            Err(RemoteError::NotConnected)
        }

        async fn run_device_flow(
            &self,
            _auth_base: &str,
            _client_id: &str,
            _start: &crystalline_remote::DeviceFlowStart,
        ) -> std::result::Result<String, RemoteError> {
            Err(RemoteError::NotConnected)
        }

        async fn validate_token(
            &self,
            _api_url: Option<&str>,
            _token: &str,
        ) -> std::result::Result<String, RemoteError> {
            Ok(self.0.to_string())
        }
    }

    /// A [`ConnectAuth`] whose device flow starts and then never finishes:
    /// enough to leave one pending flow standing for a test to cancel.
    struct HangingAuth;

    #[async_trait::async_trait]
    impl ConnectAuth for HangingAuth {
        async fn start_device_flow(
            &self,
            _auth_base: &str,
            _client_id: &str,
        ) -> std::result::Result<crystalline_remote::DeviceFlowStart, RemoteError> {
            Ok(crystalline_remote::DeviceFlowStart {
                device_code: "device".to_string(),
                user_code: "ABCD-1234".to_string(),
                verification_url: "https://github.test/device".to_string(),
                expires_in_secs: 900,
                interval_secs: 5,
            })
        }

        async fn run_device_flow(
            &self,
            _auth_base: &str,
            _client_id: &str,
            _start: &crystalline_remote::DeviceFlowStart,
        ) -> std::result::Result<String, RemoteError> {
            // Never lands: the flow is still waiting on its browser half.
            std::future::pending::<()>().await;
            unreachable!("a pending future never resolves")
        }

        async fn validate_token(
            &self,
            _api_url: Option<&str>,
            _token: &str,
        ) -> std::result::Result<String, RemoteError> {
            Ok("never".to_string())
        }
    }

    /// Forgetting a credential drops the pending device-flow record for the
    /// same identity, the way the Fluid disconnect does, freeing the
    /// one-flow-at-a-time slot. The spawned exchange itself is not stopped
    /// (see [`Engine::forget_cached_credential`]'s doc for the shared
    /// residue); what this pins is the record's removal.
    ///
    /// Observed through the engine's own one-flow-at-a-time rule: while a flow
    /// stands, a second identity's start is refused, so bob starting cleanly is
    /// the proof that alice's record was dropped rather than left standing.
    #[tokio::test]
    async fn forgetting_a_credential_drops_its_pending_device_flow() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal"))
            .await
            .with_connect_auth(Arc::new(HangingAuth));

        engine
            .start_github_identity_device_flow("alice", false)
            .await
            .expect("the flow starts and stays pending");
        assert!(
            matches!(
                engine.start_github_identity_device_flow("bob", false).await,
                Err(EngineError::ConnectInProgress)
            ),
            "a standing flow is what blocks the next one"
        );

        engine.forget_cached_credential(Some("alice")).unwrap();

        engine
            .start_github_identity_device_flow("bob", false)
            .await
            .expect("alice's flow was cancelled, so the slot is free");
    }

    /// Connecting an identity that already had one REPLACES the credential
    /// every later write resolves - the cache slot is refreshed rather than
    /// left holding the token that was just superseded. The bug this pins is
    /// silent and expensive: a person who rotates a revoked token would keep
    /// sharing with the revoked one until the process restarted.
    #[tokio::test]
    async fn a_personal_connect_refreshes_that_identitys_cached_credential() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal"))
            .await
            .with_connect_auth(Arc::new(AcceptingAuth("alice-gh")));

        let connected = engine
            .connect_github_identity_token("alice", "first-token")
            .await
            .unwrap();
        assert_eq!(connected.login.as_deref(), Some("alice-gh"));
        assert!(connected.connected_at.is_some(), "the card says since when");

        // Resolve once, so the credential is definitely cached.
        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect("alice's credential");
        assert_eq!(token.access_token, "first-token");

        engine
            .connect_github_identity_token("alice", "second-token")
            .await
            .unwrap();
        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect("alice's credential");
        assert_eq!(
            token.access_token, "second-token",
            "the reconnect must not leave the superseded token cached"
        );

        // And a personal connect never touched the machine's own slot.
        let cache = engine.github_tokens.lock().unwrap();
        assert!(
            !cache.contains_key(&credential_cache_key(&TokenIdentity::Instance, None)),
            "a personal connect is not an instance connect"
        );
    }

    /// Disconnecting forgets the credential AND the cached client built from
    /// it: a share right after a disconnect must be refused, not served the
    /// token that was just deleted.
    #[tokio::test]
    async fn disconnecting_an_identity_evicts_its_cached_credential_too() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal"))
            .await
            .with_connect_auth(Arc::new(AcceptingAuth("alice-gh")));
        engine
            .connect_github_identity_token("alice", "first-token")
            .await
            .unwrap();
        // Bob stays connected throughout: a disconnect is one credential's.
        engine
            .connect_github_identity_token("bob", "bobs-token")
            .await
            .unwrap();
        engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect("cached before the disconnect");

        let gone = engine.disconnect_github_identity("alice").await.unwrap();
        assert!(!gone.connected);
        assert!(gone.login.is_none());

        let err = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect_err("the deleted credential must not be served from cache");
        assert_eq!(err.to_string(), PERSONAL_TOKEN_MISSING);

        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Account("bob".to_string()))
            .expect("bob is untouched");
        assert_eq!(token.access_token, "bobs-token");

        // Idempotent: disconnecting again is a success, not a 404.
        assert!(
            !engine
                .disconnect_github_identity("alice")
                .await
                .unwrap()
                .connected
        );
    }

    /// Forgetting the MACHINE's credential forgets the machine's cache
    /// entries, every host's, and nobody else's: a personal credential is a
    /// different credential that this call did not delete, and evicting it
    /// would cost its owner a keychain read - a prompt, on a real machine - to
    /// recover something that never changed.
    #[tokio::test]
    async fn an_instance_disconnect_leaves_the_personal_credentials_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal"))
            .await
            .with_connect_auth(Arc::new(AcceptingAuth("alice-gh")));
        let tokens = tmp.path().join("tokens");
        write_token(&tokens, &TokenIdentity::Instance, "instance-gh");
        engine
            .connect_github_identity_token("alice", "alices-token")
            .await
            .unwrap();

        // Warm the instance slot for two hosts and alice's for one.
        engine.github_credential(None).unwrap();
        engine
            .github_credential_for(&TokenIdentity::Instance, Some("ghes.example"))
            .unwrap();
        engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .unwrap();
        assert_eq!(engine.github_tokens.lock().unwrap().len(), 3);

        engine.github_disconnect().await.unwrap();

        {
            let cache = engine.github_tokens.lock().unwrap();
            assert!(
                !cache.contains_key(&credential_cache_key(&TokenIdentity::Instance, None)),
                "the machine's own entry is gone"
            );
            assert!(
                !cache.contains_key(&credential_cache_key(
                    &TokenIdentity::Instance,
                    Some("ghes.example")
                )),
                "every host's, not only the one this call resolved"
            );
            assert!(
                cache.contains_key(&credential_cache_key(&personal("alice"), None)),
                "alice's credential was neither deleted nor invalidated"
            );
        }

        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect("alice still shares as herself");
        assert_eq!(token.access_token, "alices-token");
    }

    /// A credential the CLI deleted out from under a running daemon stops
    /// being served the moment the daemon is told, rather than at its next
    /// restart: the eviction is what the control socket reaches, and it drops
    /// every host of the named identity and nobody else's.
    ///
    /// The delete itself happened in the other process, which is why this test
    /// removes the file by hand: this call is the eviction alone.
    #[tokio::test]
    async fn a_forgotten_credential_stops_being_served_from_the_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal"))
            .await
            .with_connect_auth(Arc::new(AcceptingAuth("alice-gh")));
        let tokens = tmp.path().join("tokens");
        write_token(&tokens, &TokenIdentity::Instance, "instance-gh");
        write_token(&tokens, &personal("alice"), "alice-gh");
        write_token(&tokens, &personal("bob"), "bob-gh");

        // Warm alice on two hosts, plus bob and the machine's own.
        engine
            .github_credential_for(&personal("alice"), None)
            .unwrap();
        engine
            .github_credential_for(&personal("alice"), Some("ghes.example"))
            .unwrap();
        engine
            .github_credential_for(&personal("bob"), None)
            .unwrap();
        engine.github_credential(None).unwrap();
        assert_eq!(engine.github_tokens.lock().unwrap().len(), 4);

        // What `crystalline connect github --personal --disconnect` did over
        // in the CLI process.
        TokenStore::file_fallback_for(&personal("alice"), &tokens)
            .unwrap()
            .delete()
            .unwrap();
        engine.forget_cached_credential(Some("alice")).unwrap();

        let err = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect_err("the deleted credential must not be served from cache");
        assert_eq!(err.to_string(), PERSONAL_TOKEN_MISSING);
        {
            let cache = engine.github_tokens.lock().unwrap();
            assert!(
                !cache.contains_key(&credential_cache_key(
                    &personal("alice"),
                    Some("ghes.example")
                )),
                "every host of that identity, not only the default one"
            );
            assert!(
                cache.contains_key(&credential_cache_key(&personal("bob"), None))
                    && cache.contains_key(&credential_cache_key(&TokenIdentity::Instance, None)),
                "and nobody else's: re-reading them would cost a keychain prompt for nothing"
            );
        }

        // A name that could address something other than its own credential is
        // refused here too, rather than quietly evicting nothing.
        assert!(engine.forget_cached_credential(Some("../x")).is_err());
        // The machine's own, addressed by absence.
        engine.forget_cached_credential(None).unwrap();
        assert!(
            !engine
                .github_tokens
                .lock()
                .unwrap()
                .contains_key(&credential_cache_key(&TokenIdentity::Instance, None))
        );
    }

    /// The gap between what the auth store allows as a name and what a
    /// credential can be addressed by is taught where it is discovered - at
    /// connect time, in words that name the fix - rather than left to surface
    /// as the token store's generic refusal on a first share.
    #[tokio::test]
    async fn a_name_that_cannot_address_a_credential_is_refused_at_connect_time() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal"))
            .await
            .with_connect_auth(Arc::new(AcceptingAuth("alice-gh")));

        let err = engine
            .connect_github_identity_token("ann+lee", "some-token")
            .await
            .expect_err("'+' is outside the credential name class");
        assert_eq!(
            err.to_string(),
            "your account name 'ann+lee' cannot hold a GitHub identity - account names for sharing use lowercase letters, digits, dots, hyphens and underscores; ask an admin to recreate the account"
        );

        // Every verb on the surface says the same thing, so the card never
        // half-works for such an account.
        for err in [
            engine.github_identity_status("ann+lee").await.unwrap_err(),
            engine
                .start_github_identity_device_flow("ann+lee", false)
                .await
                .unwrap_err(),
            engine
                .disconnect_github_identity("ann+lee")
                .await
                .unwrap_err(),
        ] {
            assert!(err.to_string().contains("cannot hold a GitHub identity"));
        }

        // A rejected name is quoted through `escape_debug`, so a name carrying
        // a terminal escape cannot smuggle one into a log line or a console.
        let err = engine
            .connect_github_identity_token("ann\u{1b}[31m", "some-token")
            .await
            .expect_err("an escape is outside the class too");
        assert!(
            !err.to_string().contains('\u{1b}'),
            "the escape is rendered, not executed: {err}"
        );
        assert!(err.to_string().contains("\\u{1b}"), "{err}");
    }

    /// The default mode is unchanged behaviour: one instance credential does
    /// every write, whoever the actor is, and it reports the login the token
    /// was connected as.
    #[tokio::test]
    async fn instance_mode_shares_run_on_the_instance_token() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, None).await;
        let tokens = tmp.path().join("tokens");
        write_token(&tokens, &TokenIdentity::Instance, "instance-gh");

        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Owner)
            .expect("the instance credential resolves");
        assert_eq!(token.user_display(), Some("instance-gh"));

        // And an account actor reaches the same one: the mode, not the actor,
        // decides which credential a write runs on.
        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect("the instance credential resolves for any actor");
        assert_eq!(token.user_display(), Some("instance-gh"));
    }

    /// Strictness, locked: no personal token means a teaching refusal, never a
    /// silent fall back to the instance credential.
    #[tokio::test]
    async fn personal_mode_without_a_token_refuses_with_the_teaching_text() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal")).await;
        // The instance token is present and must not be reached for.
        write_token(&tmp.path().join("tokens"), &TokenIdentity::Instance, "inst");

        let err = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect_err("no personal token for alice");
        assert_eq!(
            err.to_string(),
            "This instance shares with personal GitHub identities. Connect yours in Fluid (profile > GitHub identity) or run 'crystalline connect github --personal', then share again."
        );
    }

    /// Each actor writes as itself: the account's own credential, the machine
    /// owner's under the fixed `owner` name, and the instance token never read.
    #[tokio::test]
    async fn personal_mode_uses_the_actors_own_token() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal")).await;
        let tokens = tmp.path().join("tokens");
        write_token(&tokens, &personal("alice"), "alice-gh");
        write_token(&tokens, &personal(OWNER_IDENTITY_NAME), "owner-gh");

        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect("alice's own credential");
        assert_eq!(token.user_display(), Some("alice-gh"));

        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Owner)
            .expect("the machine owner's credential");
        assert_eq!(token.user_display(), Some("owner-gh"));

        // Two identities never share a cached client: one entry each, and the
        // instance slot was never touched.
        let cache = engine.github_tokens.lock().unwrap();
        assert_eq!(cache.len(), 2, "one cache entry per identity");
        assert!(
            !cache.contains_key(&credential_cache_key(&TokenIdentity::Instance, None)),
            "a personal write must not read the instance credential"
        );
    }

    /// An agent over HTTP MCP has no session to be, so an unconfigured instance
    /// is told which setting names one.
    #[tokio::test]
    async fn http_agent_without_agent_identity_refuses_naming_the_setting() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal")).await;

        let err = engine
            .resolve_share_credential(&ShareActor::HttpAgent)
            .expect_err("no agent identity is configured");
        assert_eq!(err.to_string(), AGENT_IDENTITY_UNSET);
        assert!(!err.to_string().contains("github."), "{err}");
    }

    /// Every sentence that holds a command line, a setting or a host has plain
    /// words, and none of them holds any of those.
    #[test]
    fn every_refusal_with_admin_detail_has_plain_words() {
        for text in [
            github_app::KEYCHAIN_REFUSAL.to_string(),
            format!("{} (the keychain is locked)", github_app::KEYCHAIN_REFUSAL),
            RemoteError::AppCredential(
                "the saved App belongs to github.com but github.api_url points at 10.0.0.1"
                    .to_string(),
            )
            .to_string(),
            NO_CLIENT_SECRET_TO_LINK.to_string(),
            RemoteError::NotEnabled.to_string(),
            RemoteError::EndpointMissing {
                endpoint: "GET /app".to_string(),
                ghes_version: None,
            }
            .to_string(),
            PERSONAL_TOKEN_MISSING.to_string(),
            PERSONAL_LINK_MISSING.to_string(),
            reflection::hosted_refusal("alpha").to_string(),
        ] {
            let plain =
                plain_refusal_text(&text).unwrap_or_else(|| panic!("no plain words: {text}"));
            for detail in [
                "crystalline ",
                "github.",
                "service.",
                "CRYSTALLINE_",
                "10.0.0.1",
            ] {
                assert!(!plain.contains(detail), "{plain}");
            }
            // The neutral words are read by an admin too, so none says to ask one.
            let neutral =
                neutral_refusal_text(&text).unwrap_or_else(|| panic!("no neutral words: {text}"));
            assert!(!neutral.contains("Ask an admin"), "{neutral}");
            assert!(!neutral.contains("crystalline "), "{neutral}");
        }
        assert_eq!(plain_refusal_text("the domain is not there"), None);
        assert_eq!(neutral_refusal_text("the domain is not there"), None);
    }

    /// With one configured, the agent writes as that account's connected
    /// identity.
    #[tokio::test]
    async fn http_agent_resolves_through_the_configured_account() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal")).await;
        engine
            .configure(&ConfigureAction::Set {
                key: "github.agent_identity".to_string(),
                value: "bot".to_string(),
            })
            .await
            .unwrap();
        write_token(&tmp.path().join("tokens"), &personal("bot"), "bot-gh");

        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::HttpAgent)
            .expect("the bot's credential");
        assert_eq!(token.user_display(), Some("bot-gh"));
    }

    /// Reads never move: pulls, polls and probes stay on the one instance
    /// credential in personal mode, so a person with no GitHub connection of
    /// their own still sees everything the instance can see.
    #[tokio::test]
    async fn reads_stay_on_the_instance_token_in_personal_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, Some("personal")).await;
        write_token(
            &tmp.path().join("tokens"),
            &TokenIdentity::Instance,
            "instance-gh",
        );

        let (store, token) = engine
            .github_credential(None)
            .expect("the read side reads the instance credential");
        assert_eq!(
            token.expect("a token").user_display(),
            Some("instance-gh"),
            "{}",
            store.kind()
        );
        // ... while a write in the same mode, with no personal token, refuses.
        assert!(
            engine.resolve_share_credential(&ShareActor::Owner).is_err(),
            "the write side must not borrow the instance credential"
        );
    }

    /// Neither setting is a start-time snapshot: a mode flipped through the
    /// settings path is honoured by the very next resolution, in both
    /// directions, with no restart.
    #[tokio::test]
    async fn a_live_mode_flip_is_honoured_by_the_next_resolution() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, None).await;
        let tokens = tmp.path().join("tokens");
        write_token(&tokens, &TokenIdentity::Instance, "instance-gh");
        write_token(&tokens, &personal(OWNER_IDENTITY_NAME), "owner-gh");

        let (_api_url, token) = engine.resolve_share_credential(&ShareActor::Owner).unwrap();
        assert_eq!(token.user_display(), Some("instance-gh"));

        engine
            .configure(&ConfigureAction::Set {
                key: "github.share_identity".to_string(),
                value: "personal".to_string(),
            })
            .await
            .unwrap();
        let (_api_url, token) = engine.resolve_share_credential(&ShareActor::Owner).unwrap();
        assert_eq!(
            token.user_display(),
            Some("owner-gh"),
            "the flip to personal is live"
        );

        engine
            .configure(&ConfigureAction::Unset {
                key: "github.share_identity".to_string(),
            })
            .await
            .unwrap();
        let (_api_url, token) = engine.resolve_share_credential(&ShareActor::Owner).unwrap();
        assert_eq!(
            token.user_display(),
            Some("instance-gh"),
            "and the flip back is live too"
        );
    }

    /// The login a share records as its author is the one the acting credential
    /// was connected as, in BOTH modes: instance mode names the instance's own
    /// login rather than nobody, which is what makes a mixed-mode team's
    /// proposals read consistently.
    ///
    /// Asserted on the credential half, and the test below pins that the
    /// provider half reads the login from exactly here. That split is not
    /// tidiness: building the provider builds a `reqwest` client, which loads
    /// the platform trust store - on macOS that reaches the OS keychain, the
    /// one thing no test in this tree may touch, and it is not hypothetical.
    /// This test used to call the provider half twice and was measured at over
    /// four minutes (killed by the runner's slow timeout) against
    /// milliseconds for every neighbour that resolves only the credential.
    ///
    /// A test-injected provider names whatever login it was given, which is
    /// why every mock-driven share in this tree records a null author.
    #[tokio::test]
    async fn a_share_acts_as_the_login_its_credential_was_connected_as() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, None).await;
        let tokens = tmp.path().join("tokens");
        write_token(&tokens, &TokenIdentity::Instance, "instance-gh");
        write_token(&tokens, &personal("alice"), "alice-gh");

        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Owner)
            .expect("the instance credential resolves");
        assert_eq!(
            token.user_display(),
            Some("instance-gh"),
            "instance mode records the login it shares as too"
        );

        engine
            .configure(&ConfigureAction::Set {
                key: "github.share_identity".to_string(),
                value: "personal".to_string(),
            })
            .await
            .unwrap();
        let (_api_url, token) = engine
            .resolve_share_credential(&ShareActor::Account("alice".to_string()))
            .expect("alice's own credential");
        assert_eq!(
            token.user_display(),
            Some("alice-gh"),
            "the actor's own login"
        );
    }

    /// And the provider half really does take its login from the credential
    /// the test above resolves, rather than from anywhere else.
    ///
    /// A source pin rather than a call, for the reason that test states: the
    /// only thing this function adds to `resolve_share_credential` is an HTTP
    /// client whose construction reads the machine's trust store. What is left
    /// worth checking is the wiring, and the wiring is readable.
    #[test]
    fn the_share_provider_takes_its_login_from_the_resolved_credential() {
        let source = include_str!("origins.rs");
        let start = source
            .find("fn resolve_share_provider")
            .expect("no resolve_share_provider");
        let rest = &source[start..];
        // Up to the closing brace at the function's own indentation, which no
        // nested block can reach. Move this function to another nesting level
        // and this slice stops being its body - so move the pattern with it.
        let body = &rest[..rest.find("\n    }").unwrap_or(rest.len())];
        assert!(
            body.contains(".resolve_share_credential_in(actor, effective.mode)"),
            "the provider resolves the same credential: {body}"
        );
        assert!(
            body.contains("token.user_display()"),
            "and reports the login that credential carries: {body}"
        );
    }

    /// The cache key separates every identity from every other one and from the
    /// instance, per host: a name can never be read as a host or as another
    /// identity, because the allowlist keeps the separator out of a name.
    #[test]
    fn cache_keys_never_collide_across_identities_and_hosts() {
        let keys = [
            credential_cache_key(&TokenIdentity::Instance, None),
            credential_cache_key(&TokenIdentity::Instance, Some("ghes.example")),
            credential_cache_key(&personal("alice"), None),
            credential_cache_key(&personal("alice"), Some("ghes.example")),
            credential_cache_key(&personal("alice.ghes"), None),
            credential_cache_key(&personal("bob"), None),
        ];
        let unique: HashSet<&String> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len(), "{keys:?}");
    }

    /// A personal token that cannot write the repository is the one failure
    /// this mode adds, and the message says what to ask for rather than
    /// reporting a bare 403.
    #[test]
    fn a_personal_403_teaches_the_collaborator_requirement() {
        let err = enrich_write_error(
            RemoteError::api(
                403,
                "Resource not accessible by personal access token".to_string(),
            ),
            Some("alice"),
            "team/knowledge",
        );
        assert_eq!(
            err.to_string(),
            "your GitHub account @alice needs write access to team/knowledge - ask a maintainer to add you as a collaborator."
        );
    }

    /// A 403 that is no permission refusal (an archived repository, a
    /// ruleset, a secondary rate limit) gets GitHub's own message with the
    /// repository, never the collaborator advice: adding a collaborator
    /// would not clear it.
    #[test]
    fn an_archived_repo_403_is_not_collaborator_advice() {
        let archived = || RemoteError::api(403, "Repository was archived so is read-only.");
        let expected =
            "GitHub refused the write to acme/kb: Repository was archived so is read-only.";
        for login in [Some("alice"), None] {
            assert_eq!(
                share_write_error(archived(), login, "acme/kb").to_string(),
                expected,
                "{login:?}"
            );
        }
        assert_eq!(
            enrich_write_error(archived(), Some("alice"), "acme/kb").to_string(),
            expected
        );
        let ruleset = RemoteError::api(403, "Repository rule violations found");
        let text = share_write_error(ruleset, None, "acme/kb").to_string();
        assert!(!text.contains("write access"), "{text}");
        assert!(text.contains("Repository rule violations found"), "{text}");
    }

    /// A secondary limit reaches the share as a rate limit and passes both
    /// rewrites unchanged: it is no refusal of the write.
    #[test]
    fn a_secondary_limit_is_no_refusal_of_the_write() {
        let limited = || RemoteError::RateLimited {
            reset: None,
            answer: None,
        };
        for login in [Some("alice"), None] {
            assert!(
                matches!(
                    share_write_error(limited(), login, "acme/kb"),
                    RemoteError::RateLimited { .. }
                ),
                "{login:?}"
            );
        }
    }

    /// GitHub's three permission refusals still teach the collaborator
    /// requirement, whatever their case.
    #[test]
    fn a_permission_403_still_is() {
        for message in [
            "Resource not accessible by integration",
            "Must have push access to repository",
            "Permission to acme/kb.git denied to alice.",
            "resource NOT accessible by personal access token",
        ] {
            assert!(
                share_write_error(RemoteError::api(403, message), Some("alice"), "acme/kb")
                    .to_string()
                    .contains("@alice needs write access to acme/kb"),
                "{message}"
            );
            assert_eq!(
                share_write_error(RemoteError::api(403, message), None, "acme/kb").to_string(),
                crystalline_remote::error::no_write_access_guidance("acme/kb"),
                "{message}"
            );
        }
    }

    /// A share on the instance credential that GitHub refuses with a plain
    /// 403 says the account cannot write the repository; personal mode keeps
    /// its own words, and the organization-policy refusals pass unchanged.
    #[test]
    fn a_share_403_on_the_instance_credential_says_the_account_cannot_write() {
        let forbidden =
            || RemoteError::api(403, "Resource not accessible by integration".to_string());
        assert_eq!(
            share_write_error(forbidden(), None, "acme/kb").to_string(),
            "Your GitHub account cannot write to acme/kb, so neither a direct commit nor a proposal can be made. Ask the repository's admins for write access."
        );
        assert!(
            share_write_error(forbidden(), Some("alice"), "acme/kb")
                .to_string()
                .contains("@alice needs write access")
        );
        let sso = RemoteError::SsoAuthorizationRequired {
            org: "acme".to_string(),
            url: "https://github.com/orgs/acme/sso".to_string(),
        };
        let text = sso.to_string();
        assert_eq!(share_write_error(sso, None, "acme/kb").to_string(), text);
    }

    /// The two organization-policy refusals are 403s upstream too, but the
    /// provider has already said what actually has to happen, and adding a
    /// collaborator clears neither. They reach the caller word for word.
    #[test]
    fn organization_policy_refusals_survive_personal_mode_unchanged() {
        let sso = RemoteError::SsoAuthorizationRequired {
            org: "acme".to_string(),
            url: "https://github.com/orgs/acme/sso?authorization_request=abc".to_string(),
        };
        let expected = sso.to_string();
        let enriched = enrich_write_error(sso, Some("alice"), "acme/knowledge");
        assert_eq!(enriched.to_string(), expected);
        assert!(
            !enriched.to_string().contains("ask a maintainer"),
            "{enriched}"
        );

        let restricted = RemoteError::OauthAppRestricted {
            org: "acme".to_string(),
        };
        let expected = restricted.to_string();
        let enriched = enrich_write_error(restricted, Some("alice"), "acme/knowledge");
        assert_eq!(enriched.to_string(), expected);
        assert!(
            !enriched.to_string().contains("ask a maintainer"),
            "{enriched}"
        );
    }

    /// An expired personal token names the reconnect flow: the instance-level
    /// "use configure to sign in again" is the wrong instruction for a person
    /// whose own connection lapsed.
    #[test]
    fn an_expired_personal_token_names_the_reconnect_flow() {
        let err = enrich_write_error(RemoteError::auth_expired(), Some("alice"), "team/knowledge");
        assert!(
            err.to_string().contains("reconnect your GitHub identity"),
            "{err}"
        );
        assert!(err.to_string().contains("in your profile"), "{err}");
        assert!(
            !err.to_string().contains("crystalline "),
            "a person may not be an admin: {err}"
        );
    }

    /// `origin status` names the mode a share would run in, and in personal
    /// mode whether the machine owner has connected an identity at all - the
    /// two facts the CLI renders its connection line from, since a status that
    /// only reported the instance token would tell a caller in personal mode
    /// nothing about whether their next share can go out.
    #[tokio::test]
    async fn origin_status_names_the_share_identity_and_the_owners_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, None).await;
        let tokens = tmp.path().join("tokens");
        write_token(&tokens, &TokenIdentity::Instance, "instance-gh");

        let status = engine
            .origin_status(None, false, false, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap();
        assert_eq!(status["connection"]["share_identity"], "instance");
        assert!(
            status["connection"].get("owner_identity").is_none(),
            "instance mode has no personal slot to report: {status}"
        );

        engine
            .configure(&ConfigureAction::Set {
                key: "github.share_identity".to_string(),
                value: "personal".to_string(),
            })
            .await
            .unwrap();
        let status = engine
            .origin_status(None, false, false, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap();
        assert_eq!(status["connection"]["share_identity"], "personal");
        assert_eq!(
            status["connection"]["owner_identity"]["account"],
            OWNER_IDENTITY_NAME
        );
        assert_eq!(status["connection"]["owner_identity"]["connected"], false);
        assert!(
            status["connection"]["connected"].as_bool().unwrap(),
            "the instance credential is still what reads: {status}"
        );

        write_token(&tokens, &personal(OWNER_IDENTITY_NAME), "owner-gh");
        // A status remembers a missing token for a moment; the CLI tells the
        // daemon when it writes one.
        engine
            .forget_cached_credential(Some(OWNER_IDENTITY_NAME))
            .unwrap();
        let status = engine
            .origin_status(None, false, false, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap();
        assert_eq!(status["connection"]["owner_identity"]["connected"], true);
        assert_eq!(status["connection"]["owner_identity"]["user"], "owner-gh");
    }

    /// The agent slot rides beside the owner's, on the same terms: personal
    /// mode only, and only where `github.agent_identity` names an account -
    /// which is what lets an operator running an HTTP agent see whether the
    /// bot's own shares can go out, instead of reading the owner's slot and
    /// drawing the wrong conclusion from it.
    #[tokio::test]
    async fn origin_status_names_the_agent_identity_where_one_is_configured() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, None).await;
        let tokens = tmp.path().join("tokens");
        write_token(&tokens, &TokenIdentity::Instance, "instance-gh");
        engine
            .configure(&ConfigureAction::Set {
                key: "github.agent_identity".to_string(),
                value: "share-bot".to_string(),
            })
            .await
            .unwrap();

        // Instance mode has no personal slot in play at all, agent or owner.
        let status = engine
            .origin_status(None, false, false, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap();
        assert!(
            status["connection"].get("agent_identity").is_none(),
            "instance mode reports no personal slot: {status}"
        );

        engine
            .configure(&ConfigureAction::Set {
                key: "github.share_identity".to_string(),
                value: "personal".to_string(),
            })
            .await
            .unwrap();
        let status = engine
            .origin_status(None, false, false, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap();
        let agent = &status["connection"]["agent_identity"];
        assert_eq!(agent["account"], "share-bot");
        assert_eq!(agent["connected"], false, "nothing is on file for it yet");
        assert!(
            status["connection"]["owner_identity"]["account"].is_string(),
            "the owner's slot is untouched beside it: {status}"
        );

        write_token(&tokens, &personal("share-bot"), "bot-gh");
        engine.forget_cached_credential(Some("share-bot")).unwrap();
        let status = engine
            .origin_status(None, false, false, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap();
        assert_eq!(status["connection"]["agent_identity"]["connected"], true);
        assert_eq!(status["connection"]["agent_identity"]["user"], "bot-gh");
        assert_eq!(
            status["connection"]["owner_identity"]["connected"], false,
            "the bot's credential is not the owner's: {status}"
        );
    }

    /// No agent slot where the setting names nobody: an absent
    /// `github.agent_identity` is a deployment with no HTTP agent sharing on
    /// it, not a connection somebody forgot to make.
    #[tokio::test]
    async fn origin_status_reports_no_agent_slot_when_none_is_configured() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = credential_engine(&tmp, None).await;
        write_token(
            &tmp.path().join("tokens"),
            &TokenIdentity::Instance,
            "instance-gh",
        );
        engine
            .configure(&ConfigureAction::Set {
                key: "github.share_identity".to_string(),
                value: "personal".to_string(),
            })
            .await
            .unwrap();

        let status = engine
            .origin_status(None, false, false, &crate::scope::Scope::Unrestricted)
            .await
            .unwrap();
        assert!(
            status["connection"].get("agent_identity").is_none(),
            "{status}"
        );
    }

    /// Instance-token failures keep today's texts (spec section 8), and any
    /// other failure passes through whoever was acting.
    #[test]
    fn instance_failures_and_other_errors_pass_through_untouched() {
        let untouched = enrich_write_error(
            RemoteError::api(403, "nope".to_string()),
            None,
            "team/knowledge",
        );
        assert!(untouched.to_string().contains("403"), "{untouched}");

        let offline = enrich_write_error(
            RemoteError::offline("api.github.com", "connection refused"),
            Some("alice"),
            "team/knowledge",
        );
        assert_eq!(
            offline.to_string(),
            RemoteError::offline("api.github.com", "connection refused").to_string()
        );
    }
}

#[cfg(test)]
mod announce_tests {
    use super::*;
    use crystalline_index::{PathChangeKind, TursoStore};

    fn change(kind: PathChangeKind, path: &str) -> PathChange {
        PathChange {
            kind,
            path: path.to_string(),
            from: None,
            from_permalink: None,
            permalink: None,
            checksum: None,
        }
    }

    /// A batch that returns early still announces the rows it committed.
    #[tokio::test]
    async fn pending_announcements_are_made_on_an_early_return() {
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            None,
        );
        let mut rx = engine.changes().subscribe();
        fn batch(engine: &Engine) -> Result<()> {
            let mut pending = PendingAnnouncements::new(engine);
            pending.push_path("eng", change(PathChangeKind::Modified, "a.md"));
            pending.push_path("eng", change(PathChangeKind::Modified, "b.md"));
            Err(EngineError::Internal("the third row failed".to_string()))
        }
        assert!(batch(&engine).is_err());
        let heard: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|envelope| match envelope.change {
                Change::Engram(change) => change.path,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(heard, vec!["a.md".to_string(), "b.md".to_string()]);
    }

    /// A generated listing never rides the bus, even when a report names
    /// one: the sync's delete loop still takes a reserved row recorded
    /// before the exclusion existed, and that deletion is not an engram's.
    /// Catches a report announced without the listing filter.
    #[tokio::test]
    async fn a_listing_in_a_report_is_dropped_and_the_rest_is_announced() {
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            None,
        );
        let mut rx = engine.changes().subscribe();
        engine.announce_paths(
            "eng",
            vec![
                change(PathChangeKind::Deleted, "topic/index.md"),
                change(PathChangeKind::Modified, "topic/a.md"),
            ],
            None,
        );
        let heard = rx.try_recv().unwrap();
        match heard.change {
            Change::Engram(engram) => {
                assert_eq!(engram.path, "topic/a.md");
                assert_eq!(
                    engram.permalink, "topic/a",
                    "the path's slug when none was read"
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(rx.try_recv().is_err(), "the listing was dropped");

        // A report of nothing but listings announces nothing at all.
        engine.announce_paths("eng", vec![change(PathChangeKind::Added, "index.md")], None);
        assert!(rx.try_recv().is_err());
    }

    /// The collapse sits exactly above the threshold: 32 announced paths are
    /// 32 engram events, 33 are one domain event.
    #[tokio::test]
    async fn thirty_two_paths_announce_each_and_thirty_three_collapse() {
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            None,
        );
        let paths = |n: usize| {
            (0..n)
                .map(|i| change(PathChangeKind::Added, &format!("p{i}.md")))
                .collect::<Vec<_>>()
        };
        let mut rx = engine.changes().subscribe();
        engine.announce_paths("eng", paths(crate::changes::COLLAPSE_THRESHOLD), None);
        let mut heard = Vec::new();
        while let Ok(envelope) = rx.try_recv() {
            heard.push(envelope.change);
        }
        assert_eq!(heard.len(), crate::changes::COLLAPSE_THRESHOLD);
        assert!(heard.iter().all(|c| matches!(c, Change::Engram(_))));

        engine.announce_paths("eng", paths(crate::changes::COLLAPSE_THRESHOLD + 1), None);
        let heard = rx.try_recv().unwrap();
        assert!(matches!(heard.change, Change::Domain(_)));
        assert!(rx.try_recv().is_err());
    }

    /// A pass that drops many drafts collapses the same way, so leaving
    /// review mode over a large overlay does not evict the ring.
    #[tokio::test]
    async fn a_large_batch_of_draft_drops_collapses_to_one_domain_event() {
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            None,
        );
        let drop = |i: usize| EngramChanged {
            domain: "eng".to_string(),
            permalink: format!("p{i}"),
            path: format!("p{i}.md"),
            kind: ChangeKind::Deleted,
            from: None,
            checksum: None,
            actor: Some("ada".to_string()),
            draft_of: Some("ada".to_string()),
            audience: None,
        };
        let mut rx = engine.changes().subscribe();
        engine.announce_draft_drops("eng", (0..3).map(drop).collect());
        for _ in 0..3 {
            assert!(matches!(rx.try_recv().unwrap().change, Change::Engram(_)));
        }
        engine.announce_draft_drops(
            "eng",
            (0..=crate::changes::COLLAPSE_THRESHOLD).map(drop).collect(),
        );
        assert!(matches!(rx.try_recv().unwrap().change, Change::Domain(_)));
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(test)]
mod hidden_copy_tests {
    use super::*;
    use crystalline_core::config::DomainEntry;
    use crystalline_index::TursoStore;
    use crystalline_remote::{CredentialKind, MountRecord, SourceRecord, SourceSet};

    /// An engine with `notes` registered and a connected source `acme` that
    /// keeps the name `notes` and has never answered, so `notes` is hidden.
    async fn engine_hiding_notes(dir: &Path) -> Engine {
        let store = TursoStore::open_in_memory().await.unwrap();
        let mut config = GlobalConfig::default();
        let root = dir.join("notes");
        std::fs::create_dir_all(&root).unwrap();
        config
            .domains
            .insert("notes".to_string(), DomainEntry::file(root));
        let engine = Engine::new(Arc::new(StoreLock::new(store)), config, None, None);
        let remote = dir.join("remote");
        crystalline_remote::update_sources(&remote, |file| {
            file.upsert(SourceRecord {
                url: "http://127.0.0.1:9".to_string(),
                name: "acme".to_string(),
                account: "ada".to_string(),
                kind: CredentialKind::Token,
                token_endpoint: None,
                revocation_endpoint: None,
                connected_at: crystalline_core::time::now(),
                mounts: vec![MountRecord {
                    remote: "notes".to_string(),
                    local: "notes".to_string(),
                }],
                domains: None,
                from_env: false,
            });
            Ok(())
        })
        .unwrap();
        let set = SourceSet::load(remote, engine.local_domains(), |_| None);
        engine.set_sources(Arc::new(set));
        assert!(engine.shadowed_domains().contains("notes"));
        engine
    }

    /// Review N3: a co-editing room's save into a draft of a domain that
    /// became hidden is refused as an unregistered domain.
    #[tokio::test]
    async fn a_room_save_into_a_hidden_domain_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_hiding_notes(tmp.path()).await;
        let view = DomainView::for_actor(&engine, "notes", &HashSet::new(), "ada").unwrap();
        let p: crate::params::SaveParams = serde_json::from_value(json!({
            "domain": "notes",
            "identifier": "page",
            "content": "---\ntype: engram\ntitle: Page\npermalink: page\nstatus: stable\n---\n\n# Page\n",
            "expected_checksum": "",
        }))
        .unwrap();
        let refused = engine
            .save_engram_in_overlay(&view, &p, "page.md")
            .await
            .unwrap_err();
        assert!(
            matches!(refused, EngineError::UnknownDomain { .. }),
            "{refused}"
        );
    }

    /// Review N1: the collaboration verbs' common entry refuses a hidden
    /// copy, so share, withdraw, discard and resolve never act on it.
    #[tokio::test]
    async fn the_origin_lock_refuses_a_hidden_domain() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = engine_hiding_notes(tmp.path()).await;
        let refused = engine.origin_lock_registered("notes").unwrap_err();
        assert!(
            matches!(refused, EngineError::UnknownDomain { .. }),
            "{refused}"
        );
    }
}

#[cfg(test)]
mod manifest_skill_tests {
    use super::*;
    use crystalline_index::TursoStore;

    /// A co-editing room's save into a draft of the MANIFEST refuses a skill
    /// text, as every other writer of MANIFEST text does.
    #[tokio::test]
    async fn a_room_draft_save_never_makes_the_manifest_a_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("notes");
        std::fs::create_dir_all(&root).unwrap();
        let manifest = "---\ntype: manifest\ntitle: notes\npermalink: manifest\ntags:\n  - \
                        manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# notes\n\n\
                        ## When to Use\n\n- Route here for notes questions\n";
        std::fs::write(root.join("MANIFEST.md"), manifest).unwrap();
        let mut config = GlobalConfig::default();
        config
            .domains
            .insert("notes".to_string(), DomainEntry::file(root.clone()));
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(Arc::new(StoreLock::new(store)), config, None, None)
            .with_state_dir(tmp.path().join("state"));
        engine.sync(Some("notes")).await.unwrap();
        let view = DomainView::for_actor(&engine, "notes", &HashSet::new(), "ada").unwrap();
        let p: crate::params::SaveParams = serde_json::from_value(json!({
            "domain": "notes",
            "identifier": "manifest",
            "content": manifest.replace(
                "type: manifest",
                "type: skill\nname: notes-checks\ndescription: Runs the notes checks.",
            ),
            "expected_checksum": sha256_hex(manifest.as_bytes()),
        }))
        .unwrap();
        let refused = engine
            .save_engram_in_overlay(&view, &p, "MANIFEST.md")
            .await
            .unwrap_err();
        assert_eq!(refused.to_string(), MANIFEST_NO_SKILL);
        assert_eq!(
            std::fs::read_to_string(root.join("MANIFEST.md")).unwrap(),
            manifest
        );
    }
}

#[cfg(test)]
mod pending_cache_tests {
    use super::*;
    use crystalline_index::TursoStore;

    fn entry(root: &Path, shared: bool, age: std::time::Duration) -> PendingEntry {
        PendingEntry {
            generation: 0,
            root: root.to_path_buf(),
            manifest: manifest_stamp(root),
            at: std::time::Instant::now().checked_sub(age).unwrap(),
            shared,
            domain_id: DomainId(7),
            recorded: RecordedPaths {
                any: true,
                under_reflections: Vec::new(),
            },
        }
    }

    /// A remembered entry answers only under the key it was filled under:
    /// the generation, the root and the MANIFEST's stamp; on a database
    /// other instances share, for `VISIBILITY_TTL` at most, since their
    /// writes are never announced here (R83).
    #[tokio::test]
    async fn a_remembered_entry_holds_only_under_its_key_and_its_age() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("MANIFEST.md"), "---\ntitle: eng\n---\n").unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            None,
        );
        let ttl = crate::changes::VISIBILITY_TTL;
        let past_ttl = ttl + std::time::Duration::from_secs(1);
        let ask = |root: &Path| {
            engine.remembered_paths(
                "eng",
                engine.reflection_generation("eng"),
                root,
                manifest_stamp(root),
            )
        };
        let put = |e: PendingEntry| {
            engine
                .pending_cache
                .lock()
                .unwrap()
                .insert("eng".to_string(), e)
        };

        put(entry(&root, false, past_ttl));
        assert!(ask(&root).is_some(), "a store of its own: no age limit");
        assert!(ask(&tmp.path().join("other")).is_none(), "another root");

        put(entry(&root, true, std::time::Duration::ZERO));
        assert!(ask(&root).is_some(), "a shared store, young");
        put(entry(&root, true, past_ttl));
        assert!(ask(&root).is_none(), "a shared store, past the window");

        put(entry(&root, false, std::time::Duration::ZERO));
        std::fs::write(root.join("MANIFEST.md"), "---\ntitle: eng, longer\n---\n").unwrap();
        assert!(ask(&root).is_none(), "the MANIFEST changed");

        put(entry(&root, false, std::time::Duration::ZERO));
        assert!(ask(&root).is_some());
        engine.bump_reflection_generation("eng");
        assert!(ask(&root).is_none(), "a bump forgets the entry");
        put(entry(&root, false, std::time::Duration::ZERO));
        assert!(
            ask(&root).is_none(),
            "an entry filled under the old generation never matches again"
        );
    }

    /// The row id the gate remembers with the rows answers under the same
    /// key and age, and never while a rename pauses the domain, whose row
    /// is looked up fresh (F2).
    #[tokio::test]
    async fn a_remembered_row_id_holds_only_with_its_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("eng");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("MANIFEST.md"), "---\ntitle: eng\n---\n").unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            GlobalConfig::default(),
            None,
            None,
        );
        let past_ttl = crate::changes::VISIBILITY_TTL + std::time::Duration::from_secs(1);
        let put = |e: PendingEntry| {
            engine
                .pending_cache
                .lock()
                .unwrap()
                .insert("eng".to_string(), e)
        };

        assert_eq!(
            engine.remembered_domain_id("eng", &root),
            None,
            "nothing yet"
        );
        put(entry(&root, false, std::time::Duration::ZERO));
        assert_eq!(engine.remembered_domain_id("eng", &root), Some(DomainId(7)));
        assert_eq!(
            engine.remembered_domain_id("eng", &tmp.path().join("other")),
            None,
            "another root"
        );
        put(entry(&root, true, past_ttl));
        assert_eq!(
            engine.remembered_domain_id("eng", &root),
            None,
            "a shared store, past the window"
        );
        put(entry(&root, false, std::time::Duration::ZERO));
        engine.rename_pause.pause(&["eng", "platform"]);
        assert_eq!(
            engine.remembered_domain_id("eng", &root),
            None,
            "a paused domain's row is looked up fresh"
        );
        engine.rename_pause.resume(&["eng", "platform"]);
        assert_eq!(engine.remembered_domain_id("eng", &root), Some(DomainId(7)));
        engine.bump_reflection_generation("eng");
        assert_eq!(
            engine.remembered_domain_id("eng", &root),
            None,
            "a bump forgets the row id with the rows"
        );
    }

    /// An empty row `doctor --fix` drops takes the row id the gate may
    /// remember of its name along: a name registered again later gets a new
    /// row, never the dropped one's id.
    #[tokio::test]
    async fn a_dropped_empty_row_forgets_its_remembered_id() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("gone");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("MANIFEST.md"), "---\ntitle: gone\n---\n").unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        store
            .upsert_domain("gone", Some(&root.to_string_lossy()), DomainKind::File)
            .await
            .unwrap();
        let cfg = GlobalConfig::default();
        let config_path = tmp.path().join("config.yaml");
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        let engine = Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg,
            None,
            Some(config_path),
        )
        .with_state_dir(tmp.path().join("state"));
        engine.pending_cache.lock().unwrap().insert(
            "gone".to_string(),
            entry(&root, false, std::time::Duration::ZERO),
        );
        assert_eq!(
            engine.remembered_domain_id("gone", &root),
            Some(DomainId(7))
        );
        let fixed = engine.collect_orphaned_domains(None, false).await.unwrap();
        let row = fixed["considered"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["domain"] == "gone")
            .cloned()
            .unwrap_or_else(|| panic!("{fixed}"));
        assert_eq!(row["row_dropped"], true, "{row}");
        assert_eq!(engine.remembered_domain_id("gone", &root), None);
    }
}

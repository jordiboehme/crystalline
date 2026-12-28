//! The durable per-domain origin state: which repository and branch a domain
//! tracks, the base snapshot manifest change detection compares against, the
//! open share proposals and any outstanding conflicts.
//!
//! Everything here is rooted at a directory the caller passes in (the
//! service resolves it through `crystalline_core::config::origin_state_dir`,
//! one directory per domain):
//!
//! ```text
//! <dir>/state.json        the OriginState, saved atomically
//! <dir>/walk-cache.json   what the last report saw of the working tree, see
//!                         `walk_cache`; safe to delete
//! <dir>/base/             a snapshot of the domain subtree as of base_commit
//! <dir>/artifacts/<kind>/ the team-domain mirror of the out-of-subtree
//!                         artifact folders (skills, mcps) a MANIFEST declares
//! <dir>/conflicts/<id>/   per-conflict copies of the base and upstream sides
//! <dir>/proposed/<sha256> a copy of each file an open or merged proposal
//!                         carries, named by the digest of its bytes
//! ```
//!
//! The `proposed/` folder is what lets a discard put a file back to the
//! content an open proposal carries without asking GitHub for it. It is
//! bounded by the open proposals: a copy exists only for the added or
//! modified files of an Open or Merged record ([`proposed_copies_kept`]),
//! each at most the size a share accepts, and identical content is stored
//! once. Every share, pull, withdrawal and subscribe prunes it down to that
//! set ([`prune_proposed_copies`]).
//!
//! Relative paths are always forward-slash normalized in [`OriginState`] and
//! on the wire; the platform path separator only appears at the filesystem
//! boundary, in [`base_path`] and the conflict helpers below it. Every rel
//! path crossing that boundary is validated there: anything shaped like a
//! traversal, an absolute path or a Windows drive-prefix component is
//! rejected with [`RemoteError::State`] naming the offending path rather than
//! turned into a write outside the base tree. Upstream repository content is
//! untrusted input in this feature's threat model, so this validation is not
//! optional hardening, it is the boundary the rest of the crate relies on.
//!
//! Every operation here is plain, synchronous `std::fs`: this module knows
//! nothing about async runtimes, and callers on an async runtime wrap calls
//! in `spawn_blocking` themselves.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crystalline_core::time::{self, Stamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::RemoteError;
use crate::merge::ConflictKind;

/// The current [`OriginState::version`]. `save` refuses to write a state
/// carrying any other value: a version mismatch means either corrupt state
/// or a future format this build does not understand, and guessing at either
/// is worse than failing loudly.
pub const CURRENT_VERSION: u32 = 1;

/// The file in a domain's origin state folder that records that the team
/// declined this instance's claim of the domain's evolve home: it holds the
/// address that was declined. While it is there the instance does not claim
/// the home again; a person removing `evolve_home` here takes it away.
pub const EVOLVE_HOME_DECLINED_FILE: &str = "evolve_home_declined";

/// How many entries [`OriginState::push_history`] keeps.
const HISTORY_CAP: usize = 20;

const STATE_FILE_NAME: &str = "state.json";
const BASE_DIR_NAME: &str = "base";
const BASE_TMP_DIR_NAME: &str = "base.tmp";
const CONFLICTS_DIR_NAME: &str = "conflicts";
const CONFLICT_BASE_FILE_NAME: &str = "base";
const CONFLICT_UPSTREAM_FILE_NAME: &str = "upstream";
const ARTIFACTS_DIR_NAME: &str = "artifacts";
const PROPOSED_DIR_NAME: &str = "proposed";

/// The durable state of one domain's connection to its GitHub origin.
///
/// Saved as `state.json` under the domain's origin state directory. Everything
/// needed to resume work after a restart lives here: what has been pulled in
/// already (`base_commit`, `files`), what is waiting for review (`proposals`),
/// what happened to proposals that already left (`history`) and what still
/// needs a human or agent decision (`conflicts`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OriginState {
    /// The on-disk format version. Currently always [`CURRENT_VERSION`].
    pub version: u32,
    /// The repository this domain tracks, `owner/name`.
    pub repo: String,
    /// The branch this domain tracks.
    pub branch: String,
    /// The last origin commit fully integrated locally. Empty before the
    /// first pull.
    pub base_commit: String,
    /// The ETag of the last branch-ref probe, for conditional polling.
    pub ref_etag: Option<String>,
    /// When the branch was last checked for new upstream commits.
    #[serde(default, with = "time::serde::stamp_option")]
    pub last_checked: Option<Stamp>,
    /// The base snapshot manifest: relative path to stamp, the prefilter
    /// [`crate::changes::detect_local_changes`] uses to skip hashing files
    /// that plainly have not changed.
    pub files: BTreeMap<String, BaseStamp>,
    /// For a markdown base copy that is valid UTF-8 and whose LF form differs
    /// from its bytes (an origin file held as CRLF), the SHA-256 of that LF
    /// form, keyed like `files`. Crystalline writes LF, so a local file equals
    /// its base copy as LF; this digest says so without reading the base
    /// copy. Written only by [`OriginState::record_base`]. An entry missing
    /// here (a state from 0.22.0) is covered by reading the base copy instead.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lf_digests: BTreeMap<String, String>,
    /// Share proposals still open for review.
    pub proposals: Vec<Proposal>,
    /// Merged or withdrawn proposals kept for status display, newest first,
    /// capped at 20 by [`OriginState::push_history`].
    pub history: Vec<Proposal>,
    /// Direct commits this machine put on the connected branch, newest first,
    /// capped at 20 by [`OriginState::push_direct_share`] like `history`. A
    /// list of its own rather than `Proposal` records: a proposal number is a
    /// forge identifier and every reader of `history` treats it as one.
    #[serde(default)]
    pub direct_shares: Vec<DirectShare>,
    /// The last refusal of a direct commit, at most one per GitHub login the
    /// refused share went out on (see [`DirectRefusal::login`]). Empty when
    /// direct commits work or were never tried. Absent from a state written
    /// before 0.24.3, which reads as empty; a single refusal object, the shape
    /// an early 0.24.3 build wrote, reads as a one-element list.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "one_or_many_refusals"
    )]
    pub direct_refused: Vec<DirectRefusal>,
    /// Conflicts from a previous pull still waiting to be resolved.
    pub conflicts: Vec<Conflict>,
    /// The GitHub stack number linking the open proposals, once two or more
    /// layers exist. `None` while zero or one proposal is open, and always
    /// `None` on the fallback (no-stacks) path. A recreate after a withdraw
    /// repair allocates a NEW number - stack numbers come from the same
    /// sequence as issue and pull request numbers.
    #[serde(default)]
    pub stack_number: Option<u64>,
    /// The cached probe verdict: does this origin's forge serve the stacked
    /// pull request endpoints? `None` = never probed (the next stacked-path
    /// operation probes and records). A fresh subscribe starts at `None`, so
    /// re-subscribing re-probes.
    #[serde(default)]
    pub stacks_available: Option<bool>,
    /// True from just before a withdraw repair dissolves the stack until the
    /// repair's recreate completes, so an interrupted repair is visible and
    /// the next share or withdraw finishes it before doing its own work.
    #[serde(default)]
    pub repair_pending: bool,
    /// True when a proposal was opened but its stack create/extend call
    /// failed after retries: the chain is degraded (a PR outside the stack),
    /// not wrong. Retried at the start of share, withdraw and status.
    #[serde(default)]
    pub stack_link_pending: bool,
    /// Every share branch Crystalline wants gone upstream, oldest first: a
    /// merged share's, a declined share's once the next share superseded it,
    /// and a withdrawn share's. Written in the same save that retires the
    /// record, so a crash between the save and the cleanup only delays the
    /// delete. The on-disk key is the one the merged-branch queue was first
    /// written under; no released build wrote it.
    #[serde(rename = "merged_branches", default)]
    pub retire_queue: Vec<QueuedBranch>,
    /// GitHub's numeric ids of the repository this domain is connected to
    /// and of its owner, recorded when the domain was connected through the
    /// GitHub App (or, for a domain connected before, on the App's first
    /// good lookup). GitHub keeps a repository's id through a rename and a
    /// transfer and redirects the old name, so the name alone cannot tell a
    /// transfer or a reused name; these can. `None` until recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_ids: Option<RepositoryIds>,
}

/// GitHub's numeric ids of a repository and of the account that owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryIds {
    /// The repository's `id`: kept through a rename and a transfer, new for
    /// a new repository under a reused name.
    pub repository: u64,
    /// The owner's `owner.id`: changes when the repository is transferred.
    pub owner: u64,
}

/// The recorded shape of a file in the base snapshot: enough to tell, without
/// reading the file, whether it might have changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseStamp {
    /// The SHA-256 hex digest of the file's content as of the base snapshot.
    pub sha256: String,
    /// The file's size in bytes as of the base snapshot.
    pub size: u64,
}

/// How many feedback items a proposal record keeps (the newest by
/// `submitted_at`); older items fall off on each refresh.
pub const FEEDBACK_CAP: usize = 50;

/// One piece of review feedback on a proposal: a review body, an inline
/// review comment (with its file and line), or a plain conversation comment.
/// Read-only: Crystalline surfaces these, it never posts any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackItem {
    /// The commenting user's login.
    pub author: String,
    /// The comment or review body, verbatim.
    pub body: String,
    /// The file the comment is anchored to, for a review comment.
    #[serde(default)]
    pub path: Option<String>,
    /// The line the comment is anchored to, for a review comment.
    #[serde(default)]
    pub line: Option<u64>,
    /// When it was submitted, RFC 3339 as the forge reported it.
    pub submitted_at: String,
    /// Which of the three feedback channels it came through.
    pub kind: FeedbackKind,
}

/// The channel a [`FeedbackItem`] came through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    /// The body of a submitted review.
    Review,
    /// An inline review comment, anchored to a file and line.
    ReviewComment,
    /// A plain conversation (issue) comment.
    Comment,
}

/// A share proposal (a GitHub pull request) opened from local changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    /// The proposal number.
    pub number: u64,
    /// The web URL a human reviews the proposal at.
    pub url: String,
    /// The branch carrying the proposed commits.
    pub branch: String,
    /// The proposal title.
    pub title: String,
    /// When the proposal was opened.
    #[serde(with = "time::serde::stamp")]
    pub created_at: Stamp,
    /// The proposal's current lifecycle state.
    pub status: ProposalStatus,
    /// The files the proposal changes.
    pub files: Vec<ProposedFile>,
    /// The sha of the last commit Crystalline put on the proposal branch,
    /// `None` on a record from before this field existed - divergence cannot
    /// be detected until the first share-update adopts the live head.
    #[serde(default)]
    pub head_commit: Option<String>,
    /// The sha of a commit this machine is in the middle of pushing onto the
    /// proposal branch: written and saved BEFORE the branch is moved, cleared
    /// in the same save that promotes it to `head_commit` once the whole
    /// update landed.
    ///
    /// It exists so a half-finished update heals instead of wedging. If the
    /// branch move succeeds and the step after it fails (or the process dies
    /// before the final save), the live branch head is ahead of `head_commit`
    /// and every later share would otherwise read that as a reviewer's
    /// amendment and refuse forever, with no retry that could ever clear it.
    /// A live head equal to this field is our own interrupted push, so the
    /// next share adopts it and carries on. `None` on a settled record and on
    /// every record written before this field existed.
    #[serde(default)]
    pub pending_head_commit: Option<String>,
    /// The upstream base commit the proposal's tree was last built on.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// approved, changes_requested or commented, absent when no review
    /// exists.
    #[serde(default)]
    pub review_state: Option<String>,
    /// Review feedback on the proposal, capped at [`FEEDBACK_CAP`] newest
    /// items.
    #[serde(default)]
    pub feedback: Vec<FeedbackItem>,
    /// Set on every share-update and feedback refresh.
    #[serde(default, with = "time::serde::stamp_option")]
    pub updated_at: Option<Stamp>,
    /// The GitHub login the share that opened this proposal acted as, recorded
    /// at share time from the acting credential's stored user.
    ///
    /// A chain's layers may be authored by different people, so this is per
    /// proposal rather than per domain: it is what a stack rail names each
    /// layer's owner from. It never changes once set, matching the forge, where
    /// a pull request stays with whoever opened it: a person or a run that
    /// updates or amends it adds a commit under its own credential, and that
    /// commit is what names who made the change.
    ///
    /// `None` on a record written before this field existed and whenever the
    /// acting credential carries no login to name (the environment token),
    /// which is unknown rather than nobody: the next share that can name itself
    /// fills it in.
    #[serde(default)]
    pub author_login: Option<String>,
}

/// The lifecycle state of a [`Proposal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposalStatus {
    /// Still open for review.
    Open,
    /// Merged into the tracked branch.
    Merged,
    /// Closed without merging.
    Declined,
    /// Closed by this machine's own withdraw, not by a reviewer.
    #[serde(rename = "withdrawn")]
    Withdrawn,
}

/// One file changed by a [`Proposal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedFile {
    /// The file's domain-relative path (not repo-relative: the same space
    /// every other local layer in this crate uses, so it compares directly
    /// against [`OriginState::files`] and the pull-side override in
    /// `crystalline_remote::ops` without a subpath translation).
    pub path: String,
    /// How the file changed.
    pub change: ProposedChange,
    /// The SHA-256 hex digest of the file's new content, absent when
    /// `change` is [`ProposedChange::Deleted`].
    pub sha256: Option<String>,
    /// The git blob sha of the shared content, recorded at share time so a
    /// cascade replay can rebuild the layer's tree without re-reading the
    /// local file, which may have changed since. `None` on a record written
    /// before this field existed (pre-0.17.0) and whenever `change` is
    /// [`ProposedChange::Deleted`], which carries no content.
    #[serde(default)]
    pub blob_sha: Option<String>,
    /// The shared content's size in bytes, recorded at share time so this
    /// record can stand in for a [`BaseStamp`] when a stacked chain's
    /// effective tip is assembled (see `crystalline_remote::ops`): a stamp
    /// needs both halves, and the digest alone would leave the size to be
    /// guessed. `None` on a record written before this field existed
    /// (pre-0.17.0) and whenever `change` is [`ProposedChange::Deleted`],
    /// which carries no content.
    #[serde(default)]
    pub size: Option<u64>,
}

/// How a single file changed within a [`Proposal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposedChange {
    /// The file is new in the proposal.
    Added,
    /// The file's content changed in the proposal.
    Modified,
    /// The file is removed by the proposal.
    Deleted,
}

/// One direct commit this machine put on the connected branch (a share of a
/// domain whose MANIFEST declares `sharing: direct`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectShare {
    /// The commit's sha on the forge.
    pub sha: String,
    /// The web address a person opens the commit at, when the forge has one.
    pub url: Option<String>,
    /// The commit message's first line: the share's effective title.
    pub title: String,
    /// When the commit landed.
    #[serde(with = "time::serde::stamp")]
    pub shared_at: Stamp,
    /// The login the share acted as, as [`Proposal::author_login`] records it.
    pub author_login: Option<String>,
    /// The files the commit changed, the same record a proposal keeps.
    pub files: Vec<ProposedFile>,
}

/// A direct commit the connected branch refused for one GitHub login: the
/// login, the branch, the forge's own sentence and when. While it is recorded,
/// a share by that login on a `sharing: direct` domain falls back to a
/// proposal when the branch refuses it again; a direct commit that lands for
/// that login clears it. Another login's shares never read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectRefusal {
    /// The login the refused share went out on
    /// ([`crate::ops::ShareOptions::author_login`]), `None` when that
    /// credential names nobody. Absent from a refusal recorded before logins
    /// were, which reads as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// The branch that refused.
    pub branch: String,
    /// The forge's sentence naming the rule, verbatim.
    pub message: String,
    /// When the refusal came back.
    #[serde(with = "time::serde::stamp")]
    pub refused_at: Stamp,
}

/// Reads `direct_refused` as a list, or as the single object (or null) an
/// early 0.24.3 build wrote, which becomes a one-element (or empty) list.
fn one_or_many_refusals<'de, D>(deserializer: D) -> Result<Vec<DirectRefusal>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<DirectRefusal>),
        One(DirectRefusal),
    }
    Ok(match Option::<OneOrMany>::deserialize(deserializer)? {
        None => Vec::new(),
        Some(OneOrMany::Many(all)) => all,
        Some(OneOrMany::One(one)) => vec![one],
    })
}

/// An unresolved conflict from a previous pull, recorded so it can be
/// revisited: what path, what kind, and copies of the two sides that could
/// not be merged automatically (see [`record_conflict_files`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Conflict {
    /// Eight lowercase hex characters, naming `conflicts/<id>/` on disk. See
    /// [`new_conflict_id`].
    pub id: String,
    /// The file's path, relative to the domain root.
    pub path: String,
    /// How the conflict came about.
    pub kind: ConflictKind,
    /// The base commit in effect when the conflict was detected.
    pub base_commit: String,
    /// The upstream commit the conflicting change came from.
    pub upstream_commit: String,
    /// When the conflict was detected.
    #[serde(with = "time::serde::stamp")]
    pub detected_at: Stamp,
}

/// A share branch waiting to be deleted upstream once no open pull request is
/// based on it or comes from it. Deleting a branch closes every open pull
/// request based on it, and the forge will not reopen one, so the branch goes
/// only once nothing uses it: a merged share's pull requests are moved to
/// `onto` first, a declined or withdrawn share's are never moved, because
/// moving them would change what they propose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedBranch {
    /// The share's pull request number.
    pub number: u64,
    /// The share branch to delete.
    pub branch: String,
    /// The branch the share's pull requests belong on: for a merged share the
    /// branch it merged into, for a declined or withdrawn one the branch it
    /// was based on.
    pub onto: String,
    /// Which verb retired the share.
    #[serde(default)]
    pub why: RetireWhy,
    /// Why the branch is still there, once a cleanup had to keep it.
    #[serde(default)]
    pub kept: Option<BranchKept>,
}

/// Why a queued branch was kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchKept {
    /// The open pull request in the way, or `None` when the open pull requests
    /// could not be listed or the delete was refused.
    pub blocked_by: Option<u64>,
    /// The forge's own answer, as the error displays it; empty when there is
    /// none (a head or a declined or withdrawn base blocker).
    pub reason: String,
    /// What kept it.
    #[serde(default)]
    pub kind: KeptKind,
}

/// Which verb retired a share. A value a newer build wrote loads as `Merged`,
/// which serde only allows on the last variant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetireWhy {
    /// A declined share, superseded by the next share.
    Declined,
    /// A withdrawn share.
    Withdrawn,
    /// A merged share.
    #[default]
    #[serde(other)]
    Merged,
}

/// What keeps a queued branch. A value a newer build wrote loads as `Base`,
/// which serde only allows on the last variant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptKind {
    /// An open pull request from this repository comes from it.
    Head,
    /// A pull request based on it cannot move, because `onto` is gone.
    TargetGone,
    /// GitHub refused the delete for good.
    DeleteRefused,
    /// A merged entry's pull request still waits to move onto it.
    Awaited,
    /// An open pull request is based on it (or the listing failed).
    #[default]
    #[serde(other)]
    Base,
}

impl QueuedBranch {
    /// What kept this branch, or `None` while nothing did.
    pub fn kept_kind(&self) -> Option<KeptKind> {
        self.kept.as_ref().map(|kept| kept.kind)
    }

    /// The one sentence every surface shows for a kept branch, or `None`
    /// while nothing kept it.
    pub fn kept_message(&self) -> Option<String> {
        let kept = self.kept.as_ref()?;
        let branch = &self.branch;
        Some(match (kept.kind, kept.blocked_by) {
            (KeptKind::DeleteRefused, _) => format!(
                "Branch {branch} could not be deleted: {}. Delete it by hand.",
                kept.reason.strip_suffix('.').unwrap_or(&kept.reason)
            ),
            (_, None) => format!(
                "Branch {branch} is kept: the open pull requests could not be listed. The next sync tries again."
            ),
            (KeptKind::Base, Some(number)) => match self.why {
                RetireWhy::Merged => format!(
                    "Branch {branch} is kept: pull request #{number} is based on it and could not be moved to {}. The next sync tries again.",
                    self.onto
                ),
                RetireWhy::Declined => format!(
                    "Branch {branch} is kept: pull request #{number} is based on it. The share was declined, so Crystalline does not move the pull request. Once it is closed or moved, the next sync deletes the branch."
                ),
                RetireWhy::Withdrawn => format!(
                    "Branch {branch} is kept: pull request #{number} is based on it. The share was withdrawn, so Crystalline does not move the pull request. Once it is closed or moved, the next sync deletes the branch."
                ),
            },
            (KeptKind::Head, Some(number)) => {
                format!("Branch {branch} is kept: pull request #{number} comes from it.")
            }
            (KeptKind::Awaited, Some(number)) => {
                format!("Branch {branch} is kept: pull request #{number} is still to move onto it.")
            }
            (KeptKind::TargetGone, Some(number)) => format!(
                "Branch {branch} is kept: pull request #{number} is based on it and could not be moved to {}, because that branch no longer exists. Move or close pull request #{number} by hand.",
                self.onto
            ),
        })
    }
}

impl OriginState {
    /// Records `bytes` as the base content of `rel`: its stamp in `files`, and
    /// its LF digest in `lf_digests` when it has one (removed otherwise).
    pub fn record_base(&mut self, rel: &str, bytes: &[u8]) {
        self.files.insert(
            rel.to_string(),
            BaseStamp {
                sha256: sha256_hex(bytes),
                size: bytes.len() as u64,
            },
        );
        match lf_digest(rel, bytes) {
            Some(digest) => {
                self.lf_digests.insert(rel.to_string(), digest);
            }
            None => {
                self.lf_digests.remove(rel);
            }
        }
    }

    /// Forgets `rel`'s base stamp and its LF digest.
    pub fn forget_base(&mut self, rel: &str) {
        self.files.remove(rel);
        self.lf_digests.remove(rel);
    }

    /// A fresh, empty state for a domain that has never pulled from `repo`
    /// yet: `base_commit` empty, every collection empty, at
    /// [`CURRENT_VERSION`].
    pub fn new(repo: impl Into<String>, branch: impl Into<String>) -> OriginState {
        OriginState {
            version: CURRENT_VERSION,
            repo: repo.into(),
            branch: branch.into(),
            base_commit: String::new(),
            ref_etag: None,
            last_checked: None,
            files: BTreeMap::new(),
            lf_digests: BTreeMap::new(),
            proposals: Vec::new(),
            history: Vec::new(),
            direct_shares: Vec::new(),
            direct_refused: Vec::new(),
            conflicts: Vec::new(),
            stack_number: None,
            stacks_available: None,
            repair_pending: false,
            stack_link_pending: false,
            retire_queue: Vec::new(),
            repository_ids: None,
        }
    }

    /// Loads the state saved under `dir`, or `None` when `dir/state.json`
    /// does not exist yet (a domain that has never connected to an origin).
    ///
    /// Any content that is not valid JSON in the expected shape is a
    /// [`RemoteError::State`] naming the path, not a panic and not a value
    /// silently treated as absent: corrupt state must never be mistaken for
    /// "no state yet".
    pub fn load(dir: &Path) -> Result<Option<OriginState>, RemoteError> {
        let path = dir.join(STATE_FILE_NAME);
        match std::fs::read_to_string(&path) {
            Ok(contents) => serde_json::from_str(&contents)
                .map(Some)
                .map_err(|e| RemoteError::State(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Saves this state under `dir`, creating `dir` if it does not exist yet.
    ///
    /// Writes a temporary file in the same directory and renames it over
    /// `state.json`, so a reader (including a concurrent load from another
    /// process) never observes a partially written file. Refuses to save a
    /// state whose `version` is not [`CURRENT_VERSION`]: writing an
    /// unsupported version to disk would make it unreadable by the code that
    /// is supposed to load it back.
    pub fn save(&self, dir: &Path) -> Result<(), RemoteError> {
        if self.version != CURRENT_VERSION {
            return Err(RemoteError::State(format!(
                "cannot save origin state at version {}: this build only writes version {CURRENT_VERSION}",
                self.version
            )));
        }
        std::fs::create_dir_all(dir)?;
        let json = serde_json::to_string_pretty(self).map_err(|e| {
            RemoteError::State(format!("could not serialize the origin state: {e}"))
        })?;
        let path = dir.join(STATE_FILE_NAME);
        let tmp = dir.join(format!("{STATE_FILE_NAME}.tmp.{}", std::process::id()));
        std::fs::write(&tmp, json.as_bytes())?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Inserts `proposal` at the front of `history` and truncates to the
    /// newest 20, so `history` always reads newest first and never grows
    /// without bound.
    pub fn push_history(&mut self, proposal: Proposal) {
        self.history.insert(0, proposal);
        self.history.truncate(HISTORY_CAP);
    }

    /// The refusal recorded for `login`, if any. Only an exact match counts:
    /// one person's refusal never steers another person's share.
    pub fn direct_refusal_for(&self, login: Option<&str>) -> Option<&DirectRefusal> {
        self.direct_refused
            .iter()
            .find(|refusal| refusal.login.as_deref() == login)
    }

    /// Records `refusal`, replacing the one recorded for the same login.
    pub fn record_direct_refusal(&mut self, refusal: DirectRefusal) {
        self.direct_refused
            .retain(|recorded| recorded.login != refusal.login);
        self.direct_refused.push(refusal);
    }

    /// Clears the refusal recorded for `login`, and says whether there was one.
    /// Every other login's refusal stays.
    pub fn clear_direct_refusal(&mut self, login: Option<&str>) -> bool {
        let before = self.direct_refused.len();
        self.direct_refused
            .retain(|recorded| recorded.login.as_deref() != login);
        self.direct_refused.len() != before
    }

    /// Inserts `share` at the front of `direct_shares` and truncates to the
    /// newest 20, the rule [`OriginState::push_history`] keeps.
    pub fn push_direct_share(&mut self, share: DirectShare) {
        self.direct_shares.insert(0, share);
        self.direct_shares.truncate(HISTORY_CAP);
    }
}

/// The filesystem path of `rel`'s copy in the base snapshot under `dir`.
///
/// `rel` always uses forward slashes (the convention `OriginState` and every
/// other function in this module follow); this is the one place that gets
/// translated to the platform's own separator, via `to_platform_path`,
/// which also validates it. A `rel` that is empty, absolute, normalizes to
/// no components at all, or has a `.`, `..`, `:` or `\` component is
/// rejected with [`RemoteError::State`] naming the offending path rather
/// than joined onto `dir`. Every base-tree writer and reader in this module
/// funnels through here, so this is the one place upstream content shaped
/// like a path-traversal or a Windows drive-prefix attempt is turned away
/// before it ever reaches the filesystem.
pub fn base_path(dir: &Path, rel: &str) -> Result<PathBuf, RemoteError> {
    Ok(dir.join(BASE_DIR_NAME).join(to_platform_path(rel)?))
}

/// Writes `bytes` as `rel`'s base snapshot copy under `dir`, creating any
/// parent directories it needs.
///
/// `rel` is validated by [`base_path`] before anything is written: a path
/// shaped like a traversal, an absolute path or a Windows drive-prefix
/// attempt is rejected with [`RemoteError::State`] naming the offending
/// path, and nothing is written.
pub fn write_base_file(dir: &Path, rel: &str, bytes: &[u8]) -> Result<(), RemoteError> {
    let path = base_path(dir, rel)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Test seam: how many times [`read_base_file`] ran on this thread.
    pub(crate) static BASE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The SHA-256 of `bytes` read as LF, for a markdown file that is valid UTF-8
/// and whose LF form differs from its bytes; `None` for anything else.
pub(crate) fn lf_digest(rel: &str, bytes: &[u8]) -> Option<String> {
    let is_markdown = Path::new(rel)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    if !is_markdown {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let lf = crystalline_core::to_lf(text);
    (lf.as_bytes() != bytes).then(|| sha256_hex(lf.as_bytes()))
}

/// Reads `rel`'s base snapshot copy under `dir`, or `None` if it has never
/// been written.
///
/// `rel` is validated by [`base_path`]: a path shaped like a traversal, an
/// absolute path or a Windows drive-prefix attempt is rejected with
/// [`RemoteError::State`] naming the offending path rather than read.
pub fn read_base_file(dir: &Path, rel: &str) -> Result<Option<Vec<u8>>, RemoteError> {
    #[cfg(test)]
    BASE_READS.with(|c| c.set(c.get() + 1));
    match std::fs::read(base_path(dir, rel)?) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Removes `rel`'s base snapshot copy under `dir`, then prunes any parent
/// directory left empty by the removal, all the way up to (but not
/// including) `base/` itself. Removing a file that was never written is not
/// an error.
///
/// `rel` is validated by [`base_path`]: a path shaped like a traversal, an
/// absolute path or a Windows drive-prefix attempt is rejected with
/// [`RemoteError::State`] naming the offending path rather than acted on.
pub fn remove_base_file(dir: &Path, rel: &str) -> Result<(), RemoteError> {
    let path = base_path(dir, rel)?;
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }

    let base_root = dir.join(BASE_DIR_NAME);
    let mut current = path.parent().map(Path::to_path_buf);
    while let Some(p) = current {
        if p == base_root || !p.starts_with(&base_root) {
            break;
        }
        let is_empty = std::fs::read_dir(&p).map(|mut entries| entries.next().is_none());
        match is_empty {
            Ok(true) => {
                std::fs::remove_dir(&p)?;
                current = p.parent().map(Path::to_path_buf);
            }
            _ => break,
        }
    }
    Ok(())
}

/// Wholesale-replaces the base snapshot under `dir` with exactly `files`:
/// every path in `files` is written, and every path that existed in the
/// previous base snapshot but is not in `files` is gone afterward.
///
/// Writes the new tree to a sibling `base.tmp/` directory first, then swaps
/// it in for `base/`, so a reader never sees a half-replaced tree.
///
/// Every key in `files` is validated by `to_platform_path` before
/// anything is written: the first one shaped like a traversal, an absolute
/// path or a Windows drive-prefix attempt fails the whole call with
/// [`RemoteError::State`] naming the offending path, and the previous
/// `base/` is left untouched.
pub fn replace_base_tree(dir: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<(), RemoteError> {
    let tmp_root = dir.join(BASE_TMP_DIR_NAME);
    // Unconditional: `exists()` follows a link, so a dangling one would skip
    // the removal and the create below would fail on it.
    crate::tree::remove_tree(&tmp_root)?;
    std::fs::create_dir_all(&tmp_root)?;
    for (rel, bytes) in files {
        let path = tmp_root.join(to_platform_path(rel)?);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }

    let base_root = dir.join(BASE_DIR_NAME);
    crate::tree::remove_tree(&base_root)?;
    std::fs::rename(&tmp_root, &base_root)?;
    Ok(())
}

/// Whether `name` has the shape of a copy name: exactly 64 lowercase hex
/// characters, the digest [`sha256_hex`] produces. A digest from a tampered
/// `state.json` that has any other shape is never joined onto a folder.
fn is_copy_name(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What stands at `<dir>/proposed`.
enum ProposedFolder {
    /// Nothing.
    Absent,
    /// A real folder, never a link to one.
    Real(PathBuf),
    /// Something else: a file, a symlink, a junction. Never read or written
    /// through.
    Other(PathBuf),
}

/// Reads `<dir>/proposed` without following it. `symlink_metadata` opens the
/// entry itself, never what it points at, and on Windows std reports a
/// junction (a name-surrogate reparse point, as `mklink /J` makes) the same
/// way it reports a symlink: `is_symlink()` is true and `is_dir()` false. So
/// a junction lands in [`ProposedFolder::Other`] exactly as a symlink does,
/// and the copy names inside are judged by `read_regular_file` and the
/// prune's `DirEntry::file_type` under the same rule.
fn proposed_folder(dir: &Path) -> Result<ProposedFolder, RemoteError> {
    let path = dir.join(PROPOSED_DIR_NAME);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(ProposedFolder::Real(path)),
        Ok(_) => Ok(ProposedFolder::Other(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProposedFolder::Absent),
        Err(e) => Err(e.into()),
    }
}

/// Keeps `bytes` as a copy of a file a proposal carries, under
/// `<dir>/proposed/<sha256>`, and returns that digest.
///
/// A copy that is already there and still hashes to its name is left alone.
/// Anything else at that name (a copy that no longer matches, a link) is
/// replaced: the bytes go to `<sha256>.tmp` first, created new after any
/// stale one is removed, and are then renamed over the name, so a reader
/// never sees half a copy. A `proposed` that is not a real folder (a file or
/// a link) is refused, and nothing is written through it.
pub fn write_proposed_copy(dir: &Path, bytes: &[u8]) -> Result<String, RemoteError> {
    use std::io::Write as _;

    let sha = sha256_hex(bytes);
    let folder = match proposed_folder(dir)? {
        ProposedFolder::Real(path) => path,
        ProposedFolder::Absent => {
            let path = dir.join(PROPOSED_DIR_NAME);
            std::fs::create_dir_all(dir)?;
            std::fs::create_dir(&path)?;
            path
        }
        ProposedFolder::Other(path) => {
            return Err(RemoteError::State(format!(
                "{} is not a folder; no copy of a proposed file is written through it",
                path.display()
            )));
        }
    };
    let path = folder.join(&sha);
    if read_regular_file(&path)?.is_some_and(|kept| sha256_hex(&kept) == sha) {
        return Ok(sha);
    }
    let tmp = folder.join(format!("{sha}.tmp"));
    crate::tree::remove_tree(&tmp)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    file.write_all(bytes)?;
    drop(file);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_file() => crate::tree::remove_tree(&path)?,
        _ => {}
    }
    std::fs::rename(&tmp, &path)?;
    Ok(sha)
}

/// The bytes of a regular file at `path`, or `None` when nothing or anything
/// other than a regular file (a link, a folder) is there.
fn read_regular_file(path: &Path) -> Result<Option<Vec<u8>>, RemoteError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    read_optional(path)
}

/// The kept copy of the file a proposal carries at digest `sha256`, or
/// `None` when there is none to trust.
///
/// `None` covers every way a copy can be missing or wrong: a name that is
/// not a digest, no `proposed` folder or one that is not a real folder, no
/// regular file under that name, and bytes that do not hash to the name. A
/// copy that fails its digest is left where it is; the next
/// [`write_proposed_copy`] of the right bytes replaces it. Reading never
/// changes anything on disk.
pub fn read_proposed_copy(dir: &Path, sha256: &str) -> Result<Option<Vec<u8>>, RemoteError> {
    if !is_copy_name(sha256) {
        return Ok(None);
    }
    let ProposedFolder::Real(folder) = proposed_folder(dir)? else {
        return Ok(None);
    };
    Ok(read_regular_file(&folder.join(sha256))?.filter(|bytes| sha256_hex(bytes) == sha256))
}

/// Removes every entry of `<dir>/proposed` that is not a copy named in
/// `keep`: copies no record carries any more, stray `.tmp` files and anything
/// that is not a regular file. The folder itself goes once it is empty, and
/// a `proposed` that is not a real folder is removed as it stands (a link as
/// a link, never what it points at). A missing folder is not an error.
pub fn prune_proposed_copies(dir: &Path, keep: &BTreeSet<String>) -> Result<(), RemoteError> {
    let folder = match proposed_folder(dir)? {
        ProposedFolder::Absent => return Ok(()),
        ProposedFolder::Other(path) => return crate::tree::remove_tree(&path),
        ProposedFolder::Real(path) => path,
    };
    for entry in std::fs::read_dir(&folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let regular = entry.file_type().is_ok_and(|t| t.is_file());
        if regular && keep.contains(&name) {
            continue;
        }
        crate::tree::remove_tree(&entry.path())?;
    }
    let now_empty = std::fs::read_dir(&folder)
        .map(|mut e| e.next().is_none())
        .unwrap_or(false);
    if now_empty {
        let _ = std::fs::remove_dir(&folder);
    }
    Ok(())
}

/// The copies `state` still needs: the digest of every added or modified
/// file of every record in `state.proposals` that is Open or Merged, the
/// records a chain tip is built from. A Declined or Withdrawn record is
/// never in the tip, so its copies are not kept.
pub fn proposed_copies_kept(state: &OriginState) -> BTreeSet<String> {
    state
        .proposals
        .iter()
        .filter(|p| matches!(p.status, ProposalStatus::Open | ProposalStatus::Merged))
        .flat_map(|p| p.files.iter())
        .filter(|f| matches!(f.change, ProposedChange::Added | ProposedChange::Modified))
        .filter_map(|f| f.sha256.clone())
        .collect()
}

/// The team-domain artifact mirror directory under `dir`, `<dir>/artifacts`.
/// Holds one subdirectory per provisioned artifact kind, each mirroring the
/// upstream folder an out-of-subtree provisioning decl points at, so a team
/// domain's `resolve_source_roots` can scan its skills or MCP configs from
/// here even though only the domain subtree was materialized into the working
/// tree.
pub fn artifacts_dir(dir: &Path) -> PathBuf {
    dir.join(ARTIFACTS_DIR_NAME)
}

/// The mirror subdirectory for one artifact `kind_id` (`skills`, `commands`,
/// `agents` or `mcps`), `<dir>/artifacts/<kind_id>`.
///
/// `kind_id` is always one of the four fixed
/// `crystalline_core::manifest::ArtifactType` identifiers, produced by this
/// crate rather than read off untrusted upstream content, so it carries no
/// traversal risk of its own; the file paths written beneath it are the
/// untrusted part and are validated by [`to_platform_path`] like every other
/// write in this module.
fn artifact_kind_dir(dir: &Path, kind_id: &str) -> PathBuf {
    artifacts_dir(dir).join(kind_id)
}

/// Clears `<dir>/artifacts/<kind_id>` and rewrites it from `files` (relative
/// path to bytes), creating parent directories as needed.
///
/// Clear-then-write: the kind directory is removed first, so an upstream
/// folder that shed files or went empty leaves no stale bytes behind. An
/// empty `files` therefore leaves the kind directory absent, which the scan
/// reads as nothing to provision.
///
/// Every key in `files` is validated by `to_platform_path` before it is
/// written: the first one shaped like a traversal, an absolute path or a
/// Windows drive-prefix attempt fails the whole call with
/// [`RemoteError::State`] naming the offending path, so upstream artifact
/// content can never escape the mirror.
pub fn replace_artifact_kind(
    dir: &Path,
    kind_id: &str,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<(), RemoteError> {
    let kind_dir = artifact_kind_dir(dir, kind_id);
    crate::tree::remove_tree(&kind_dir)?;
    for (rel, bytes) in files {
        let path = kind_dir.join(to_platform_path(rel)?);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

/// Prunes `<dir>/artifacts` down to exactly the kind directories in `keep`:
/// any other entry (a kind whose decl was dropped upstream, or stray content)
/// is removed, and the `artifacts` directory itself is removed once nothing
/// is left, so a MANIFEST that dropped its whole Provisioning section leaves
/// no mirror behind. A missing `artifacts` directory is not an error.
pub fn prune_artifact_kinds(dir: &Path, keep: &BTreeSet<&str>) -> Result<(), RemoteError> {
    let artifacts = artifacts_dir(dir);
    let entries = match std::fs::read_dir(&artifacts) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if keep.contains(name.as_str()) {
            continue;
        }
        let path = entry.path();
        crate::tree::remove_tree(&path)?;
    }
    let now_empty = std::fs::read_dir(&artifacts)
        .map(|mut e| e.next().is_none())
        .unwrap_or(false);
    if now_empty {
        let _ = std::fs::remove_dir(&artifacts);
    }
    Ok(())
}

/// Checks every path in `files` against its on-disk base snapshot copy,
/// returning the relative paths that are missing or whose size or content no
/// longer match the recorded [`BaseStamp`]. An empty result means the base
/// snapshot is fully intact. Used by recovery, orchestrated by a later task.
///
/// Every key in `files` is validated by [`base_path`]: the first one shaped
/// like a traversal, an absolute path or a Windows drive-prefix attempt
/// fails the whole call with [`RemoteError::State`] naming the offending
/// path.
pub fn verify_base(
    dir: &Path,
    files: &BTreeMap<String, BaseStamp>,
) -> Result<Vec<String>, RemoteError> {
    let mut bad = Vec::new();
    for (rel, stamp) in files {
        let path = base_path(dir, rel)?;
        match std::fs::metadata(&path) {
            Ok(meta) => {
                if meta.len() != stamp.size {
                    bad.push(rel.clone());
                    continue;
                }
                let bytes = std::fs::read(&path)?;
                if sha256_hex(&bytes) != stamp.sha256 {
                    bad.push(rel.clone());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => bad.push(rel.clone()),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(bad)
}

/// The directory holding `id`'s recorded conflict copies under `dir`.
///
/// `id` must be exactly 8 lowercase ASCII hexadecimal characters, the format
/// produced by [`new_conflict_id`]. A malformed id from a tampered state file
/// is rejected with [`RemoteError::State`] naming the offending id, without
/// touching the filesystem.
fn conflict_dir(dir: &Path, id: &str) -> Result<PathBuf, RemoteError> {
    if id.len() != 8
        || !id
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err(RemoteError::State(format!(
            "rejected conflict id (must be 8 lowercase hex chars): {id}"
        )));
    }
    Ok(dir.join(CONFLICTS_DIR_NAME).join(id))
}

/// Records the pre-advance base and upstream copies of a conflicting file
/// under `conflicts/<id>/`, so a later resolution step can present both
/// sides without needing them to still be reachable upstream or in the
/// working tree. `None` on either side (the file did not exist there) writes
/// no file for that side, and removes one if a previous call had written it.
///
/// `id` must be exactly 8 lowercase hexadecimal characters. A malformed id
/// from a tampered state file is rejected with [`RemoteError::State`] naming
/// the offending id.
pub fn record_conflict_files(
    dir: &Path,
    id: &str,
    base: Option<&[u8]>,
    upstream: Option<&[u8]>,
) -> Result<(), RemoteError> {
    let conflict_dir = conflict_dir(dir, id)?;
    std::fs::create_dir_all(&conflict_dir)?;
    write_or_clear(&conflict_dir.join(CONFLICT_BASE_FILE_NAME), base)?;
    write_or_clear(&conflict_dir.join(CONFLICT_UPSTREAM_FILE_NAME), upstream)?;
    Ok(())
}

fn write_or_clear(path: &Path, content: Option<&[u8]>) -> Result<(), RemoteError> {
    match content {
        Some(bytes) => std::fs::write(path, bytes)?,
        None => match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        },
    }
    Ok(())
}

/// The two sides of a recorded conflict: `(base, upstream)`, either `None` if
/// that side was never recorded (or was recorded absent).
pub type ConflictFiles = (Option<Vec<u8>>, Option<Vec<u8>>);

/// Reads back `id`'s recorded conflict copies.
///
/// `id` must be exactly 8 lowercase hexadecimal characters. A malformed id
/// from a tampered state file is rejected with [`RemoteError::State`] naming
/// the offending id.
pub fn read_conflict_files(dir: &Path, id: &str) -> Result<ConflictFiles, RemoteError> {
    let conflict_dir = conflict_dir(dir, id)?;
    let base = read_optional(&conflict_dir.join(CONFLICT_BASE_FILE_NAME))?;
    let upstream = read_optional(&conflict_dir.join(CONFLICT_UPSTREAM_FILE_NAME))?;
    Ok((base, upstream))
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, RemoteError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Removes `id`'s recorded conflict copies entirely. Clearing a conflict
/// that was never recorded (or already cleared) is not an error.
///
/// `id` must be exactly 8 lowercase hexadecimal characters. A malformed id
/// from a tampered state file is rejected with [`RemoteError::State`] naming
/// the offending id without touching the filesystem.
pub fn clear_conflict(dir: &Path, id: &str) -> Result<(), RemoteError> {
    let conflict_dir = conflict_dir(dir, id)?;
    crate::tree::remove_tree(&conflict_dir)
}

/// A fresh conflict id: 8 lowercase hex characters drawn from a random UUID
/// v4, short enough to read comfortably in a `conflicts/<id>/` path while
/// keeping collisions practically impossible for the handful of conflicts a
/// domain has open at once.
pub fn new_conflict_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// Converts a forward-slash relative path (the only form `OriginState` and
/// the wire ever use) into a platform-native [`PathBuf`], so paths compare
/// and serialize identically across every platform this compiles for.
///
/// This is the single chokepoint every base-tree writer and reader in this
/// module funnels through before a `rel` path ever touches the filesystem,
/// so the validation lives here once rather than being repeated at each
/// call site. Rejected with [`RemoteError::State`] naming the offending
/// path:
///
/// - an empty path, or one that normalizes to no components at all (for
///   example `"."`)
/// - a leading `/` (an absolute path, not a relative one)
/// - any `.` or `..` component
/// - any component containing `:` (a Windows drive-prefix former) or `\`
///   (kept out even though `archive.rs` already normalizes backslashes
///   before content reaches this layer, so this module's own guarantee
///   never depends on a caller upstream having done so)
fn to_platform_path(rel: &str) -> Result<PathBuf, RemoteError> {
    if rel.is_empty() || rel.starts_with('/') {
        return Err(RemoteError::State(format!(
            "rejected path outside the domain tree: {rel}"
        )));
    }
    let mut path = PathBuf::new();
    let mut has_component = false;
    for part in rel.split('/') {
        if part.is_empty() {
            continue;
        }
        if part == "." || part == ".." || part.contains(':') || part.contains('\\') {
            return Err(RemoteError::State(format!(
                "rejected path outside the domain tree: {rel}"
            )));
        }
        path.push(part);
        has_component = true;
    }
    if !has_component {
        return Err(RemoteError::State(format!(
            "rejected path outside the domain tree: {rel}"
        )));
    }
    Ok(path)
}

/// The lowercase hex SHA-256 digest of `bytes`, encoded exactly like
/// `crystalline_index::sync`'s own hasher so stamps stay comparable with the
/// search index's file stamps.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut s = String::with_capacity(digest.len() * 2);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn a_state_from_before_direct_refused_loads_with_none() {
        let dir = tempfile::tempdir().unwrap();
        sample_state().save(dir.path()).unwrap();
        let path = dir.path().join("state.json");
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved.get("direct_refused").is_none(), "absent while unset");
        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert!(loaded.direct_refused.is_empty());
    }

    fn refusal(login: Option<&str>) -> DirectRefusal {
        DirectRefusal {
            login: login.map(str::to_string),
            branch: "main".to_string(),
            message: "Changes must be made through a pull request.".to_string(),
            refused_at: time::now(),
        }
    }

    #[test]
    fn a_recorded_refusal_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = sample_state();
        state.record_direct_refusal(refusal(Some("alice")));
        state.record_direct_refusal(refusal(None));
        state.save(dir.path()).unwrap();
        assert_eq!(OriginState::load(dir.path()).unwrap(), Some(state));
    }

    /// The single refusal object an early 0.24.3 build wrote, with no login,
    /// loads as one refusal recorded for no login.
    #[test]
    fn a_single_refusal_without_a_login_loads_as_a_one_element_list() {
        let dir = tempfile::tempdir().unwrap();
        sample_state().save(dir.path()).unwrap();
        let path = dir.path().join("state.json");
        let mut saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        saved["direct_refused"] = serde_json::json!({
            "branch": "main",
            "message": "Changes must be made through a pull request.",
            "refused_at": "2026-10-09T12:00:00Z",
        });
        std::fs::write(&path, saved.to_string()).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.direct_refused.len(), 1);
        assert_eq!(loaded.direct_refused[0].login, None);
        assert_eq!(loaded.direct_refused[0].branch, "main");
        assert!(loaded.direct_refusal_for(None).is_some());
        assert!(loaded.direct_refusal_for(Some("alice")).is_none());

        saved["direct_refused"] = serde_json::Value::Null;
        std::fs::write(&path, saved.to_string()).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert!(loaded.direct_refused.is_empty());
    }

    #[test]
    fn a_refusal_is_recorded_and_cleared_per_login() {
        let mut state = sample_state();
        state.record_direct_refusal(refusal(Some("alice")));
        state.record_direct_refusal(refusal(Some("alice")));
        assert_eq!(state.direct_refused.len(), 1, "one refusal per login");
        assert!(state.direct_refusal_for(Some("bob")).is_none());
        state.record_direct_refusal(refusal(Some("bob")));
        assert!(state.clear_direct_refusal(Some("bob")));
        assert!(!state.clear_direct_refusal(Some("bob")));
        assert!(state.direct_refusal_for(Some("alice")).is_some());
        assert!(!state.clear_direct_refusal(None));
        assert!(state.direct_refusal_for(Some("alice")).is_some());
    }

    #[test]
    fn repository_ids_round_trip_and_an_older_state_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = OriginState::new("acme/kb", "main");
        assert_eq!(state.repository_ids, None);
        state.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join("state.json")).unwrap();
        assert!(!text.contains("repository_ids"), "{text}");
        state.repository_ids = Some(RepositoryIds {
            repository: 55,
            owner: 7,
        });
        state.save(dir.path()).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert_eq!(
            loaded.repository_ids,
            Some(RepositoryIds {
                repository: 55,
                owner: 7
            })
        );
    }

    fn sample_state() -> OriginState {
        let mut state = OriginState::new("acme/brand-knowledge", "main");
        state.base_commit = "deadbeef".to_string();
        state.files.insert(
            "notes/example.md".to_string(),
            BaseStamp {
                sha256: "a".repeat(64),
                size: 42,
            },
        );
        state
    }

    #[test]
    fn new_state_starts_at_version_one_and_empty() {
        let state = OriginState::new("acme/brand-knowledge", "main");
        assert_eq!(state.version, 1);
        assert_eq!(state.repo, "acme/brand-knowledge");
        assert_eq!(state.branch, "main");
        assert_eq!(state.base_commit, "");
        assert!(state.files.is_empty());
        assert!(state.proposals.is_empty());
        assert!(state.history.is_empty());
        assert!(state.conflicts.is_empty());
    }

    #[test]
    fn round_trip_save_then_load_equals_original() {
        let dir = tempfile::tempdir().unwrap();
        let state = sample_state();
        state.save(dir.path()).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap();
        assert_eq!(loaded, Some(state));
    }

    #[test]
    fn load_returns_none_when_state_file_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(OriginState::load(dir.path()).unwrap(), None);
    }

    #[test]
    fn load_returns_state_error_naming_the_path_on_corrupt_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, b"not json").unwrap();
        let err = OriginState::load(dir.path()).unwrap_err();
        match err {
            crate::error::RemoteError::State(msg) => {
                assert!(msg.contains(&path.display().to_string()), "{msg}");
            }
            other => panic!("expected State error, got {other:?}"),
        }
    }

    #[test]
    fn save_leaves_no_tmp_file_behind_on_success() {
        let dir = tempfile::tempdir().unwrap();
        sample_state().save(dir.path()).unwrap();
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["state.json".to_string()], "{entries:?}");
    }

    #[test]
    fn save_creates_the_directory_if_missing() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested").join("origin");
        sample_state().save(&nested).unwrap();
        assert!(nested.join("state.json").exists());
    }

    #[test]
    fn save_rejects_a_state_with_an_unsupported_version() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = sample_state();
        state.version = 2;
        let err = state.save(dir.path()).unwrap_err();
        assert!(matches!(err, crate::error::RemoteError::State(_)));
        assert!(!dir.path().join("state.json").exists());
    }

    #[test]
    fn write_read_remove_base_file_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        write_base_file(dir.path(), "notes/example.md", b"hello world").unwrap();
        assert_eq!(
            read_base_file(dir.path(), "notes/example.md").unwrap(),
            Some(b"hello world".to_vec())
        );
        remove_base_file(dir.path(), "notes/example.md").unwrap();
        assert_eq!(
            read_base_file(dir.path(), "notes/example.md").unwrap(),
            None
        );
    }

    /// The 0.22.0 shape of the state: no `lf_digests`, and no
    /// `deny_unknown_fields`, so it reads a newer file and drops the map.
    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct OriginStateV0220 {
        version: u32,
        repo: String,
        files: BTreeMap<String, BaseStamp>,
    }

    #[test]
    fn lf_digests_round_trip_and_a_0_22_0_reader_still_loads_the_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = OriginState::new("o/r", "main");
        state.record_base("notes/a.md", b"a\r\nb\r\n");
        state.record_base("notes/lf.md", b"a\nb\n");
        state.record_base("data.csv", b"a\r\nb\r\n");
        assert_eq!(
            state.lf_digests.keys().collect::<Vec<_>>(),
            vec!["notes/a.md"],
            "only a CRLF markdown file carries a digest"
        );
        state.save(dir.path()).unwrap();
        let raw = std::fs::read_to_string(dir.path().join(STATE_FILE_NAME)).unwrap();
        assert!(raw.contains("lf_digests"));
        let old: OriginStateV0220 = serde_json::from_str(&raw).unwrap();
        assert_eq!(old.files.len(), 3);

        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.lf_digests, state.lf_digests);

        // A re-record as LF drops the digest; forget drops both.
        state.record_base("notes/a.md", b"a\nb\n");
        assert!(state.lf_digests.is_empty());
        state.record_base("notes/a.md", b"a\r\n");
        state.forget_base("notes/a.md");
        assert!(state.lf_digests.is_empty() && !state.files.contains_key("notes/a.md"));

        // A 0.22.0-shaped file without the field loads with an empty map.
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value.as_object_mut().unwrap().remove("lf_digests");
        std::fs::write(dir.path().join(STATE_FILE_NAME), value.to_string()).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert!(loaded.lf_digests.is_empty());
        let reserialized = serde_json::to_string(&loaded).unwrap();
        assert!(!reserialized.contains("lf_digests"));
    }

    /// A `state.json` without `last_checked` loads as `None`, and a stamp
    /// that is there reads and writes back as 0.33 wrote it.
    #[test]
    fn old_state_without_last_checked_loads() {
        let dir = tempfile::tempdir().unwrap();
        let old = r#"{"version":1,"repo":"o/r","branch":"main","base_commit":"","ref_etag":null,"files":{},"proposals":[],"history":[],"conflicts":[]}"#;
        std::fs::write(dir.path().join(STATE_FILE_NAME), old).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.last_checked, None);
        let written = serde_json::to_string(&loaded).unwrap();
        assert!(written.contains(r#""last_checked":null"#), "{written}");

        let checked = old.replace(
            r#""ref_etag":null,"#,
            r#""ref_etag":null,"last_checked":"2026-01-05T10:17:19.120Z","#,
        );
        std::fs::write(dir.path().join(STATE_FILE_NAME), &checked).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert_eq!(
            loaded.last_checked,
            Stamp::from_unix(1_767_608_239, 120_000_000)
        );
        let written = serde_json::to_string(&loaded).unwrap();
        assert!(
            written.contains(r#""last_checked":"2026-01-05T10:17:19.120Z""#),
            "{written}"
        );
    }

    #[test]
    fn read_base_file_returns_none_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_base_file(dir.path(), "missing.md").unwrap(), None);
    }

    /// A direct share is recorded the way a settled proposal is: newest
    /// first, and the list stops at twenty so a domain shared every day does
    /// not grow its state file without bound.
    #[test]
    fn push_direct_share_keeps_the_newest_twenty() {
        let mut state = OriginState::new("acme/brand-knowledge", "main");
        for i in 0..21u64 {
            state.push_direct_share(DirectShare {
                sha: format!("s{i}"),
                url: None,
                title: format!("Share {i}"),
                shared_at: time::now(),
                author_login: None,
                files: Vec::new(),
            });
        }
        assert_eq!(state.direct_shares.len(), 20);
        assert_eq!(state.direct_shares[0].sha, "s20");
        assert_eq!(state.direct_shares.last().unwrap().sha, "s1");
    }

    #[test]
    fn write_base_file_still_accepts_a_nested_happy_path() {
        let dir = tempfile::tempdir().unwrap();
        write_base_file(dir.path(), "deep/nested/path/file.md", b"content").unwrap();
        assert_eq!(
            read_base_file(dir.path(), "deep/nested/path/file.md").unwrap(),
            Some(b"content".to_vec())
        );
    }

    #[test]
    fn write_base_file_rejects_a_parent_traversal_component() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_base_file(dir.path(), "../x.md", b"nope").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn read_base_file_rejects_a_parent_traversal_component() {
        let dir = tempfile::tempdir().unwrap();
        let err = read_base_file(dir.path(), "../x.md").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn remove_base_file_rejects_a_parent_traversal_component() {
        let dir = tempfile::tempdir().unwrap();
        let err = remove_base_file(dir.path(), "../x.md").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn replace_base_tree_rejects_a_parent_traversal_component() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = BTreeMap::new();
        files.insert("../x.md".to_string(), b"nope".to_vec());
        let err = replace_base_tree(dir.path(), &files).unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn verify_base_rejects_a_parent_traversal_component() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = BTreeMap::new();
        manifest.insert(
            "../x.md".to_string(),
            BaseStamp {
                sha256: sha256_hex(b"x"),
                size: 1,
            },
        );
        let err = verify_base(dir.path(), &manifest).unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn write_base_file_rejects_a_windows_drive_prefix_component() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_base_file(dir.path(), "notes/C:evil.md", b"nope").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn write_base_file_rejects_a_backslash_component() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_base_file(dir.path(), "a\\b.md", b"nope").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn write_base_file_rejects_an_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_base_file(dir.path(), "/abs.md", b"nope").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn write_base_file_rejects_an_empty_path() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_base_file(dir.path(), "", b"nope").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn write_base_file_rejects_a_path_that_normalizes_to_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_base_file(dir.path(), ".", b"nope").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn remove_base_file_prunes_now_empty_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        write_base_file(dir.path(), "a/b/c.md", b"content").unwrap();
        remove_base_file(dir.path(), "a/b/c.md").unwrap();
        assert!(!dir.path().join("base").join("a").exists());
        assert!(dir.path().join("base").exists());
    }

    #[test]
    fn remove_base_file_keeps_a_sibling_files_directory() {
        let dir = tempfile::tempdir().unwrap();
        write_base_file(dir.path(), "a/b/c.md", b"content").unwrap();
        write_base_file(dir.path(), "a/keep.md", b"content").unwrap();
        remove_base_file(dir.path(), "a/b/c.md").unwrap();
        assert!(!dir.path().join("base").join("a").join("b").exists());
        assert!(dir.path().join("base").join("a").join("keep.md").exists());
    }

    #[test]
    fn replace_base_tree_swaps_content_and_removes_stale_files() {
        let dir = tempfile::tempdir().unwrap();
        write_base_file(dir.path(), "stale.md", b"old").unwrap();

        let mut files = BTreeMap::new();
        files.insert("notes/new.md".to_string(), b"new content".to_vec());
        replace_base_tree(dir.path(), &files).unwrap();

        assert_eq!(read_base_file(dir.path(), "stale.md").unwrap(), None);
        assert_eq!(
            read_base_file(dir.path(), "notes/new.md").unwrap(),
            Some(b"new content".to_vec())
        );
        assert!(!dir.path().join("base.tmp").exists());
    }

    /// Replaces the base and checks it is a real folder with the new file.
    fn replace_and_expect_a_real_base(dir: &Path) {
        let mut files = BTreeMap::new();
        files.insert("notes/new.md".to_string(), b"new content".to_vec());
        replace_base_tree(dir, &files).unwrap();
        let meta = std::fs::symlink_metadata(dir.join("base")).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        assert_eq!(
            read_base_file(dir, "notes/new.md").unwrap(),
            Some(b"new content".to_vec())
        );
        assert!(std::fs::symlink_metadata(dir.join("base.tmp")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_link_at_base_tmp_or_base_does_not_break_the_next_replacement() {
        for name in ["base.tmp", "base"] {
            let dir = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(dir.path().join("gone"), dir.path().join(name)).unwrap();
            replace_and_expect_a_real_base(dir.path());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_dangling_junction_at_base_tmp_or_base_does_not_break_the_next_replacement() {
        for name in ["base.tmp", "base"] {
            let dir = tempfile::tempdir().unwrap();
            let gone = dir.path().join("gone");
            std::fs::create_dir(&gone).unwrap();
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(dir.path().join(name))
                .arg(&gone)
                .output()
                .unwrap();
            assert!(out.status.success(), "mklink failed");
            std::fs::remove_dir(&gone).unwrap();
            replace_and_expect_a_real_base(dir.path());
        }
    }

    #[test]
    fn a_proposed_copy_round_trips_by_its_digest() {
        let dir = tempfile::tempdir().unwrap();
        let sha = write_proposed_copy(dir.path(), b"shared\r\n").unwrap();
        assert_eq!(sha, sha256_hex(b"shared\r\n"));
        assert_eq!(
            read_proposed_copy(dir.path(), &sha).unwrap(),
            Some(b"shared\r\n".to_vec()),
            "the raw bytes, line endings and all"
        );
        assert_eq!(
            read_proposed_copy(dir.path(), &sha256_hex(b"other")).unwrap(),
            None
        );
    }

    #[test]
    fn a_second_write_of_the_same_bytes_leaves_the_copy_alone() {
        let dir = tempfile::tempdir().unwrap();
        let sha = write_proposed_copy(dir.path(), b"same").unwrap();
        let path = dir.path().join("proposed").join(&sha);
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(write_proposed_copy(dir.path(), b"same").unwrap(), sha);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before,
            "not written again"
        );
        let names: Vec<String> = std::fs::read_dir(dir.path().join("proposed"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![sha], "no tmp file left behind");
    }

    #[test]
    fn a_copy_name_that_is_not_a_digest_is_never_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("proposed")).unwrap();
        std::fs::write(dir.path().join("secret"), b"outside").unwrap();
        for name in [
            "../secret",
            "SECRET",
            "",
            &"A".repeat(64),
            &"g".repeat(64),
            &format!("{}/x", "a".repeat(62)),
        ] {
            assert_eq!(
                read_proposed_copy(dir.path(), name).unwrap(),
                None,
                "{name}"
            );
        }
    }

    #[test]
    fn a_corrupted_copy_reads_none_and_stays_until_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let sha = write_proposed_copy(dir.path(), b"right").unwrap();
        let path = dir.path().join("proposed").join(&sha);
        std::fs::write(&path, b"wrong").unwrap();
        assert_eq!(read_proposed_copy(dir.path(), &sha).unwrap(), None);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"wrong",
            "a read never removes"
        );
        write_proposed_copy(dir.path(), b"right").unwrap();
        assert_eq!(
            read_proposed_copy(dir.path(), &sha).unwrap(),
            Some(b"right".to_vec()),
            "the next write heals it"
        );
    }

    #[test]
    fn prune_keeps_exactly_the_set_and_removes_the_empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let keep_sha = write_proposed_copy(dir.path(), b"keep").unwrap();
        let drop_sha = write_proposed_copy(dir.path(), b"drop").unwrap();
        let folder = dir.path().join("proposed");
        std::fs::write(folder.join(format!("{keep_sha}.tmp")), b"half").unwrap();
        std::fs::create_dir(folder.join("stray")).unwrap();

        prune_proposed_copies(dir.path(), &BTreeSet::from([keep_sha.clone()])).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec![keep_sha.clone()]);
        assert_eq!(read_proposed_copy(dir.path(), &drop_sha).unwrap(), None);

        prune_proposed_copies(dir.path(), &BTreeSet::new()).unwrap();
        assert!(
            std::fs::symlink_metadata(&folder).is_err(),
            "the empty folder is gone"
        );
        prune_proposed_copies(dir.path(), &BTreeSet::new()).unwrap();
    }

    #[test]
    fn the_kept_set_is_every_open_or_merged_file_with_content() {
        let file = |path: &str, change, sha: Option<&str>| ProposedFile {
            path: path.to_string(),
            change,
            sha256: sha.map(str::to_string),
            blob_sha: None,
            size: None,
        };
        let record = |number, status, files| Proposal {
            number,
            url: String::new(),
            branch: String::new(),
            title: String::new(),
            created_at: time::now(),
            status,
            files,
            head_commit: None,
            pending_head_commit: None,
            base_commit: None,
            review_state: None,
            feedback: Vec::new(),
            updated_at: None,
            author_login: None,
        };
        let mut state = OriginState::new("acme/kb", "main");
        state.proposals = vec![
            record(
                1,
                ProposalStatus::Open,
                vec![
                    file("a.md", ProposedChange::Added, Some("a")),
                    file("d.md", ProposedChange::Deleted, None),
                ],
            ),
            record(
                2,
                ProposalStatus::Merged,
                vec![file("m.md", ProposedChange::Modified, Some("m"))],
            ),
            record(
                3,
                ProposalStatus::Declined,
                vec![file("x.md", ProposedChange::Modified, Some("x"))],
            ),
            record(
                4,
                ProposalStatus::Withdrawn,
                vec![file("w.md", ProposedChange::Added, Some("w"))],
            ),
        ];
        assert_eq!(
            proposed_copies_kept(&state),
            BTreeSet::from(["a".to_string(), "m".to_string()])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_proposed_is_never_written_or_read_through_and_prune_removes_it() {
        for dangling in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let elsewhere = dir.path().join("elsewhere");
            if !dangling {
                std::fs::create_dir(&elsewhere).unwrap();
                std::fs::write(elsewhere.join(sha256_hex(b"x")), b"x").unwrap();
            }
            std::os::unix::fs::symlink(&elsewhere, dir.path().join("proposed")).unwrap();

            assert!(write_proposed_copy(dir.path(), b"y").is_err());
            assert_eq!(
                read_proposed_copy(dir.path(), &sha256_hex(b"x")).unwrap(),
                None
            );
            prune_proposed_copies(dir.path(), &BTreeSet::new()).unwrap();
            assert!(std::fs::symlink_metadata(dir.path().join("proposed")).is_err());
            if !dangling {
                assert!(
                    elsewhere.join(sha256_hex(b"x")).exists(),
                    "what the link pointed at is untouched"
                );
            }
            write_proposed_copy(dir.path(), b"y").unwrap();
            let meta = std::fs::symlink_metadata(dir.path().join("proposed")).unwrap();
            assert!(meta.is_dir() && !meta.file_type().is_symlink());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_at_proposed_is_never_written_or_read_through_and_prune_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join(sha256_hex(b"x")), b"x").unwrap();
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.path().join("proposed"))
            .arg(&elsewhere)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink failed");

        assert!(write_proposed_copy(dir.path(), b"y").is_err());
        assert!(
            !elsewhere.join(sha256_hex(b"y")).exists(),
            "nothing was written through the junction"
        );
        assert_eq!(
            read_proposed_copy(dir.path(), &sha256_hex(b"x")).unwrap(),
            None
        );
        prune_proposed_copies(dir.path(), &BTreeSet::new()).unwrap();
        assert!(std::fs::symlink_metadata(dir.path().join("proposed")).is_err());
        assert!(
            elsewhere.join(sha256_hex(b"x")).exists(),
            "what the junction pointed at is untouched"
        );
        write_proposed_copy(dir.path(), b"y").unwrap();
        let meta = std::fs::symlink_metadata(dir.path().join("proposed")).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_a_copy_name_or_its_tmp_is_replaced_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"not mine").unwrap();
        let sha = sha256_hex(b"mine");
        let folder = dir.path().join("proposed");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&target, folder.join(&sha)).unwrap();
        std::os::unix::fs::symlink(&target, folder.join(format!("{sha}.tmp"))).unwrap();
        assert_eq!(read_proposed_copy(dir.path(), &sha).unwrap(), None);

        write_proposed_copy(dir.path(), b"mine").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"not mine");
        let meta = std::fs::symlink_metadata(folder.join(&sha)).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(
            read_proposed_copy(dir.path(), &sha).unwrap(),
            Some(b"mine".to_vec())
        );
    }

    #[test]
    fn verify_base_reports_missing_mismatched_and_intact() {
        let dir = tempfile::tempdir().unwrap();
        write_base_file(dir.path(), "intact.md", b"same content").unwrap();
        write_base_file(dir.path(), "mismatched.md", b"changed on disk").unwrap();

        let mut manifest = BTreeMap::new();
        manifest.insert(
            "intact.md".to_string(),
            BaseStamp {
                sha256: sha256_hex(b"same content"),
                size: "same content".len() as u64,
            },
        );
        manifest.insert(
            "mismatched.md".to_string(),
            BaseStamp {
                sha256: sha256_hex(b"original content"),
                size: "original content".len() as u64,
            },
        );
        manifest.insert(
            "missing.md".to_string(),
            BaseStamp {
                sha256: sha256_hex(b"never written"),
                size: "never written".len() as u64,
            },
        );

        let mut bad = verify_base(dir.path(), &manifest).unwrap();
        bad.sort();
        assert_eq!(
            bad,
            vec!["mismatched.md".to_string(), "missing.md".to_string()]
        );
    }

    #[test]
    fn replace_artifact_kind_clears_then_writes_and_drops_stale_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut v1 = BTreeMap::new();
        v1.insert("tide-tables/SKILL.md".to_string(), b"v1".to_vec());
        v1.insert(
            "tide-tables/scripts/chart.sh".to_string(),
            b"chart".to_vec(),
        );
        replace_artifact_kind(dir.path(), "skills", &v1).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("artifacts/skills/tide-tables/SKILL.md")).unwrap(),
            b"v1"
        );

        // A rewrite with a different file set clears the stale one first.
        let mut v2 = BTreeMap::new();
        v2.insert("harbor/SKILL.md".to_string(), b"v2".to_vec());
        replace_artifact_kind(dir.path(), "skills", &v2).unwrap();
        assert!(!dir.path().join("artifacts/skills/tide-tables").exists());
        assert_eq!(
            std::fs::read(dir.path().join("artifacts/skills/harbor/SKILL.md")).unwrap(),
            b"v2"
        );
    }

    #[test]
    fn replace_artifact_kind_with_empty_files_leaves_the_kind_dir_absent() {
        let dir = tempfile::tempdir().unwrap();
        let mut v1 = BTreeMap::new();
        v1.insert("tide-tables/SKILL.md".to_string(), b"v1".to_vec());
        replace_artifact_kind(dir.path(), "skills", &v1).unwrap();
        replace_artifact_kind(dir.path(), "skills", &BTreeMap::new()).unwrap();
        assert!(!dir.path().join("artifacts/skills").exists());
    }

    #[test]
    fn replace_artifact_kind_rejects_a_traversal_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = BTreeMap::new();
        files.insert("../evil.md".to_string(), b"nope".to_vec());
        let err = replace_artifact_kind(dir.path(), "skills", &files).unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn prune_artifact_kinds_removes_undesired_and_empties_the_artifacts_dir() {
        let dir = tempfile::tempdir().unwrap();
        let mut skills = BTreeMap::new();
        skills.insert("a/SKILL.md".to_string(), b"a".to_vec());
        replace_artifact_kind(dir.path(), "skills", &skills).unwrap();
        let mut agents = BTreeMap::new();
        agents.insert("pilot.md".to_string(), b"pilot".to_vec());
        replace_artifact_kind(dir.path(), "agents", &agents).unwrap();

        let keep: BTreeSet<&str> = ["skills"].into_iter().collect();
        prune_artifact_kinds(dir.path(), &keep).unwrap();
        assert!(dir.path().join("artifacts/skills").exists());
        assert!(!dir.path().join("artifacts/agents").exists());

        let none: BTreeSet<&str> = BTreeSet::new();
        prune_artifact_kinds(dir.path(), &none).unwrap();
        assert!(!dir.path().join("artifacts").exists());
    }

    #[test]
    fn prune_artifact_kinds_with_no_artifacts_dir_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let keep: BTreeSet<&str> = BTreeSet::new();
        prune_artifact_kinds(dir.path(), &keep).unwrap();
    }

    #[test]
    fn record_and_read_conflict_files_round_trip_including_absent_sides() {
        let dir = tempfile::tempdir().unwrap();
        let id = "abc12345";
        record_conflict_files(
            dir.path(),
            id,
            Some(b"base content"),
            Some(b"upstream content"),
        )
        .unwrap();
        let (base, upstream) = read_conflict_files(dir.path(), id).unwrap();
        assert_eq!(base, Some(b"base content".to_vec()));
        assert_eq!(upstream, Some(b"upstream content".to_vec()));
    }

    #[test]
    fn record_conflict_files_with_an_absent_side_reads_back_none() {
        let dir = tempfile::tempdir().unwrap();
        let id = "def67890";
        record_conflict_files(dir.path(), id, None, Some(b"upstream only")).unwrap();
        let (base, upstream) = read_conflict_files(dir.path(), id).unwrap();
        assert_eq!(base, None);
        assert_eq!(upstream, Some(b"upstream only".to_vec()));
    }

    #[test]
    fn clear_conflict_removes_the_conflict_directory() {
        let dir = tempfile::tempdir().unwrap();
        let id = "11112222";
        record_conflict_files(dir.path(), id, Some(b"base"), Some(b"upstream")).unwrap();
        clear_conflict(dir.path(), id).unwrap();
        let (base, upstream) = read_conflict_files(dir.path(), id).unwrap();
        assert_eq!(base, None);
        assert_eq!(upstream, None);
    }

    #[test]
    fn clear_conflict_on_an_unknown_id_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        clear_conflict(dir.path(), "ffffffff").unwrap();
    }

    #[test]
    fn new_conflict_id_is_eight_lowercase_hex_chars() {
        let id = new_conflict_id();
        assert_eq!(id.len(), 8, "{id}");
        assert!(
            id.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "{id}"
        );
    }

    #[test]
    fn new_conflict_id_is_not_trivially_constant() {
        let a = new_conflict_id();
        let b = new_conflict_id();
        assert_ne!(a, b);
    }

    #[test]
    fn push_history_inserts_at_front_and_caps_at_twenty() {
        let mut state = OriginState::new("acme/brand-knowledge", "main");
        for i in 0..25u64 {
            state.push_history(Proposal {
                number: i,
                url: format!("https://github.com/acme/brand-knowledge/pull/{i}"),
                branch: format!("share/{i}"),
                title: format!("Proposal {i}"),
                created_at: time::now(),
                status: ProposalStatus::Merged,
                files: Vec::new(),
                head_commit: None,
                pending_head_commit: None,
                base_commit: None,
                review_state: None,
                feedback: Vec::new(),
                updated_at: None,
                author_login: None,
            });
        }
        assert_eq!(state.history.len(), 20);
        assert_eq!(state.history.first().unwrap().number, 24);
        assert_eq!(state.history.last().unwrap().number, 5);
    }

    #[test]
    fn proposed_file_carries_an_optional_sha256() {
        let added = ProposedFile {
            path: "notes/new.md".to_string(),
            change: ProposedChange::Added,
            sha256: Some(sha256_hex(b"content")),
            blob_sha: None,
            size: Some(b"content".len() as u64),
        };
        let deleted = ProposedFile {
            path: "notes/old.md".to_string(),
            change: ProposedChange::Deleted,
            sha256: None,
            blob_sha: None,
            size: None,
        };
        assert!(added.sha256.is_some());
        assert!(deleted.sha256.is_none());
    }

    #[test]
    fn origin_state_stack_fields_default_and_round_trip() {
        let mut state = OriginState::new("team/knowledge", "main");
        assert_eq!(state.stack_number, None);
        assert_eq!(state.stacks_available, None);
        assert!(!state.repair_pending);
        assert!(!state.stack_link_pending);
        state.stack_number = Some(42);
        state.stacks_available = Some(true);
        state.repair_pending = true;
        state.stack_link_pending = true;
        let json = serde_json::to_string(&state).unwrap();
        let back: OriginState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.stack_number, Some(42));
        assert_eq!(back.stacks_available, Some(true));
        assert!(back.repair_pending);
        assert!(back.stack_link_pending);
    }

    #[test]
    fn a_pre_stacks_state_json_loads_with_absent_stack_fields() {
        // A 0.16.0-shaped record: none of the four stack fields present.
        let json = r#"{"version":1,"repo":"team/knowledge","branch":"main",
            "base_commit":"abc","ref_etag":null,"last_checked":null,
            "files":{},"proposals":[],"history":[],"conflicts":[]}"#;
        let state: OriginState = serde_json::from_str(json).unwrap();
        assert_eq!(state.stack_number, None);
        assert_eq!(state.stacks_available, None);
        assert!(!state.repair_pending);
        assert!(!state.stack_link_pending);
    }

    #[test]
    fn proposed_file_blob_sha_defaults_none_and_round_trips() {
        let json = r#"{"path":"a.md","change":"Added","sha256":"deadbeef"}"#;
        let pf: ProposedFile = serde_json::from_str(json).unwrap();
        assert_eq!(pf.blob_sha, None);
        let with = ProposedFile {
            path: "a.md".into(),
            change: ProposedChange::Added,
            sha256: Some("deadbeef".into()),
            blob_sha: Some("b10b".into()),
            size: None,
        };
        let back: ProposedFile =
            serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back.blob_sha.as_deref(), Some("b10b"));
    }

    #[test]
    fn proposed_file_size_defaults_none_and_round_trips() {
        let json = r#"{"path":"a.md","change":"Added","sha256":"deadbeef"}"#;
        let pf: ProposedFile = serde_json::from_str(json).unwrap();
        assert_eq!(pf.size, None, "a record from before the field existed");
        let with = ProposedFile {
            path: "a.md".into(),
            change: ProposedChange::Added,
            sha256: Some("deadbeef".into()),
            blob_sha: None,
            size: Some(7),
        };
        let back: ProposedFile =
            serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
        assert_eq!(back.size, Some(7));
    }

    #[test]
    fn clear_conflict_rejects_parent_traversal_attempt() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("conflicts")).unwrap();
        std::fs::create_dir_all(dir.path().join("sibling")).unwrap();

        let err = clear_conflict(dir.path(), "../../etc").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));

        assert!(dir.path().join("conflicts").exists());
        assert!(dir.path().join("sibling").exists());
    }

    #[test]
    fn clear_conflict_rejects_uppercase_hex() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("conflicts")).unwrap();
        std::fs::create_dir_all(dir.path().join("sibling")).unwrap();

        let err = clear_conflict(dir.path(), "ABCDEF12").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));

        assert!(dir.path().join("conflicts").exists());
        assert!(dir.path().join("sibling").exists());
    }

    #[test]
    fn clear_conflict_rejects_short_id() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("conflicts")).unwrap();
        std::fs::create_dir_all(dir.path().join("sibling")).unwrap();

        let err = clear_conflict(dir.path(), "abc").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));

        assert!(dir.path().join("conflicts").exists());
        assert!(dir.path().join("sibling").exists());
    }

    #[test]
    fn clear_conflict_rejects_long_id() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("conflicts")).unwrap();
        std::fs::create_dir_all(dir.path().join("sibling")).unwrap();

        let err = clear_conflict(dir.path(), "aaaaaaaaa").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));

        assert!(dir.path().join("conflicts").exists());
        assert!(dir.path().join("sibling").exists());
    }

    #[test]
    fn clear_conflict_rejects_empty_id() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("conflicts")).unwrap();
        std::fs::create_dir_all(dir.path().join("sibling")).unwrap();

        let err = clear_conflict(dir.path(), "").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));

        assert!(dir.path().join("conflicts").exists());
        assert!(dir.path().join("sibling").exists());
    }

    #[test]
    fn record_conflict_files_rejects_malformed_id() {
        let dir = tempfile::tempdir().unwrap();
        let err =
            record_conflict_files(dir.path(), "../../etc", Some(b"content"), None).unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn read_conflict_files_rejects_malformed_id() {
        let dir = tempfile::tempdir().unwrap();
        let err = read_conflict_files(dir.path(), "ABCDEF12").unwrap_err();
        assert!(matches!(err, RemoteError::State(_)));
    }

    #[test]
    fn a_pre_extension_state_json_loads_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"{
            "version": 1,
            "repo": "acme/brand-knowledge",
            "branch": "main",
            "base_commit": "deadbeef",
            "ref_etag": null,
            "last_checked": null,
            "files": {},
            "proposals": [{
                "number": 7,
                "url": "https://github.com/acme/brand-knowledge/pull/7",
                "branch": "crystalline/share-eng-260101120000",
                "title": "Share updates from eng",
                "created_at": "2026-01-01T12:00:00Z",
                "status": "Open",
                "files": []
            }],
            "history": [],
            "conflicts": []
        }"#;
        std::fs::write(dir.path().join("state.json"), json).unwrap();
        let state = OriginState::load(dir.path()).unwrap().unwrap();
        let prop = &state.proposals[0];
        assert_eq!(prop.head_commit, None);
        assert_eq!(prop.base_commit, None);
        assert_eq!(prop.review_state, None);
        assert!(prop.feedback.is_empty());
        assert_eq!(prop.updated_at, None);
    }

    #[test]
    fn withdrawn_status_serializes_as_lowercase_withdrawn() {
        let v = serde_json::to_value(ProposalStatus::Withdrawn).unwrap();
        assert_eq!(v, serde_json::json!("withdrawn"));
        let back: ProposalStatus = serde_json::from_value(v).unwrap();
        assert_eq!(back, ProposalStatus::Withdrawn);
    }

    #[test]
    fn feedback_kind_serializes_snake_case() {
        assert_eq!(
            serde_json::to_value(FeedbackKind::ReviewComment).unwrap(),
            serde_json::json!("review_comment")
        );
        assert_eq!(
            serde_json::to_value(FeedbackKind::Review).unwrap(),
            serde_json::json!("review")
        );
        assert_eq!(
            serde_json::to_value(FeedbackKind::Comment).unwrap(),
            serde_json::json!("comment")
        );
    }

    #[test]
    fn an_extended_proposal_round_trips_through_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = sample_state();
        state.proposals.push(Proposal {
            number: 3,
            url: "https://github.com/acme/brand-knowledge/pull/3".to_string(),
            branch: "crystalline/share-eng-260101120000-ab12".to_string(),
            title: "Share updates from eng".to_string(),
            created_at: time::now(),
            status: ProposalStatus::Open,
            files: vec![],
            head_commit: Some("cafe".to_string()),
            pending_head_commit: None,
            base_commit: Some("deadbeef".to_string()),
            review_state: Some("changes_requested".to_string()),
            feedback: vec![FeedbackItem {
                author: "octo".to_string(),
                body: "tighten the wording".to_string(),
                path: Some("notes/a.md".to_string()),
                line: Some(4),
                submitted_at: "2026-08-21T10:00:00Z".to_string(),
                kind: FeedbackKind::ReviewComment,
            }],
            updated_at: Some(time::now()),
            author_login: Some("octo".to_string()),
        });
        state.save(dir.path()).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap();
        assert_eq!(loaded, Some(state));
    }

    /// A record written before proposals recorded who shared them still loads,
    /// with no author to name. Nothing back-fills it: an old share went out on
    /// a credential this machine can no longer ask about.
    #[test]
    fn a_pre_feature_proposal_loads_with_no_author() {
        let dir = tempfile::tempdir().unwrap();
        let json = serde_json::json!({
            "version": 1,
            "repo": "acme/brand-knowledge",
            "branch": "main",
            "base_commit": "deadbeef",
            "files": {},
            "proposals": [{
                "number": 3,
                "url": "https://github.com/acme/brand-knowledge/pull/3",
                "branch": "crystalline/share-eng-260101120000-ab12",
                "title": "Share updates from eng",
                "created_at": "2026-01-01T12:00:00Z",
                "status": "Open",
                "files": []
            }],
            "history": [],
            "conflicts": []
        });
        std::fs::write(
            dir.path().join(STATE_FILE_NAME),
            serde_json::to_vec(&json).unwrap(),
        )
        .unwrap();

        let loaded = OriginState::load(dir.path()).unwrap().expect("state loads");
        assert_eq!(loaded.proposals[0].author_login, None);
    }

    #[test]
    fn a_state_saved_before_the_merged_branch_queue_loads_with_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let state = sample_state();
        state.save(dir.path()).unwrap();
        let path = dir.path().join("state.json");
        let mut raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        raw.as_object_mut().unwrap().remove("merged_branches");
        std::fs::write(&path, raw.to_string()).unwrap();
        let loaded = OriginState::load(dir.path()).unwrap().unwrap();
        assert!(loaded.retire_queue.is_empty());
    }

    fn queued(why: RetireWhy, kept: Option<BranchKept>) -> QueuedBranch {
        QueuedBranch {
            number: 3,
            branch: "crystalline/share-1".to_string(),
            onto: "main".to_string(),
            why,
            kept,
        }
    }

    fn kept(kind: KeptKind, blocked_by: Option<u64>, reason: &str) -> Option<BranchKept> {
        Some(BranchKept {
            blocked_by,
            reason: reason.to_string(),
            kind,
        })
    }

    #[test]
    fn every_kept_branch_has_its_own_sentence() {
        assert_eq!(queued(RetireWhy::Merged, None).kept_message(), None);
        let cases = [
            (
                queued(RetireWhy::Merged, kept(KeptKind::Base, Some(7), "boom")),
                "Branch crystalline/share-1 is kept: pull request #7 is based on it and could not be moved to main. The next sync tries again.",
            ),
            (
                queued(RetireWhy::Declined, kept(KeptKind::Base, None, "offline")),
                "Branch crystalline/share-1 is kept: the open pull requests could not be listed. The next sync tries again.",
            ),
            (
                queued(RetireWhy::Declined, kept(KeptKind::Base, Some(60), "")),
                "Branch crystalline/share-1 is kept: pull request #60 is based on it. The share was declined, so Crystalline does not move the pull request. Once it is closed or moved, the next sync deletes the branch.",
            ),
            (
                queued(RetireWhy::Withdrawn, kept(KeptKind::Base, Some(60), "")),
                "Branch crystalline/share-1 is kept: pull request #60 is based on it. The share was withdrawn, so Crystalline does not move the pull request. Once it is closed or moved, the next sync deletes the branch.",
            ),
            (
                queued(RetireWhy::Merged, kept(KeptKind::Head, Some(70), "")),
                "Branch crystalline/share-1 is kept: pull request #70 comes from it.",
            ),
            (
                queued(RetireWhy::Withdrawn, kept(KeptKind::Awaited, Some(50), "")),
                "Branch crystalline/share-1 is kept: pull request #50 is still to move onto it.",
            ),
            (
                QueuedBranch {
                    onto: "crystalline/share-0".to_string(),
                    ..queued(
                        RetireWhy::Merged,
                        kept(KeptKind::TargetGone, Some(50), "422"),
                    )
                },
                "Branch crystalline/share-1 is kept: pull request #50 is based on it and could not be moved to crystalline/share-0, because that branch no longer exists. Move or close pull request #50 by hand.",
            ),
            (
                queued(
                    RetireWhy::Merged,
                    kept(
                        KeptKind::DeleteRefused,
                        None,
                        "GitHub returned an unexpected answer (status 422): Reference update failed.",
                    ),
                ),
                "Branch crystalline/share-1 could not be deleted: GitHub returned an unexpected answer (status 422): Reference update failed. Delete it by hand.",
            ),
        ];
        for (entry, sentence) in cases {
            assert_eq!(entry.kept_message().as_deref(), Some(sentence), "{entry:?}");
        }
    }

    #[test]
    fn an_entry_written_before_why_and_kind_loads_as_merged_and_base() {
        let raw = serde_json::json!({
            "number": 3,
            "branch": "crystalline/share-1",
            "onto": "main",
            "kept": { "blocked_by": 7, "reason": "boom" },
        });
        let entry: QueuedBranch = serde_json::from_value(raw).unwrap();
        assert_eq!(entry.why, RetireWhy::Merged);
        assert_eq!(entry.kept_kind(), Some(KeptKind::Base));
    }

    #[test]
    fn a_why_or_kind_from_a_newer_build_loads_as_the_default() {
        let raw = serde_json::json!({
            "number": 3,
            "branch": "crystalline/share-1",
            "onto": "main",
            "why": "rebased",
            "kept": { "blocked_by": 7, "reason": "", "kind": "sideways" },
        });
        let entry: QueuedBranch = serde_json::from_value(raw).unwrap();
        assert_eq!(entry.why, RetireWhy::Merged);
        assert_eq!(entry.kept_kind(), Some(KeptKind::Base));
    }

    #[test]
    fn the_queue_keeps_its_old_key_on_disk() {
        let mut state = sample_state();
        state.retire_queue.push(queued(
            RetireWhy::Withdrawn,
            kept(KeptKind::Head, Some(70), ""),
        ));
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["merged_branches"][0]["why"], "withdrawn");
        assert_eq!(json["merged_branches"][0]["kept"]["kind"], "head");
        assert!(json.get("retire_queue").is_none(), "{json}");
    }
}

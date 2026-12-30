//! Pull-side orchestration: turning a domain's origin into local files.
//!
//! This module composes the finished building blocks of this crate into the
//! three read-side operations a domain needs against its GitHub origin:
//!
//! - [`subscribe`] downloads a repository subtree for the first time, laying
//!   down the working tree, the base snapshot and the origin state together.
//! - [`pull`] brings an already-connected domain up to date: it probes the
//!   branch, three-way merges every upstream change into the working tree,
//!   records conflicts it cannot reconcile automatically, advances the base
//!   snapshot and reconciles any share proposals that merged upstream.
//! - [`status`] reports where a domain stands relative to its origin, working
//!   fully offline from local state alone or, with a provider, filling in
//!   whether the branch has moved ahead.
//!
//! Every function is a plain async library function over a [`Provider`] trait
//! object and filesystem paths. There is no service, engine or CLI knowledge
//! here. A walk of the working tree can read all of its files, so it runs on
//! the blocking pool ([`crate::walk`]); the other filesystem work touches single
//! files and the origin state and is synchronous `std::fs`.
//!
//! ## Path spaces
//!
//! Two path spaces meet in pull. The provider's compare endpoint speaks
//! repo-relative paths (`<subpath>/notes/a.md`); every local layer - the
//! working tree, the base snapshot in [`crate::state`], conflict records and
//! proposal records - speaks domain-relative paths (`notes/a.md`). Both are
//! normalized to domain-relative in exactly one place, before the merge loop,
//! so nothing downstream has to know where the domain sits in its repository.
//!
//! ## Untrusted upstream content
//!
//! Repository content is untrusted input. Every path that reaches the
//! filesystem is validated through [`crate::state`]'s chokepoint
//! ([`crate::state::base_path`] and the conflict helpers), which rejects
//! traversal-shaped, absolute and Windows-drive-prefixed paths. Working-tree
//! writes funnel through the same validation via `checked_working_path`
//! before a byte is written, so a crafted path can never escape the domain
//! root.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crystalline_core::Sharing;
use crystalline_core::manifest::Manifest;
use crystalline_core::parse_engram;
use crystalline_core::time::{self, Stamp};

use crate::archive::{extract_repo_subtree, extract_tarball};
use crate::changes::{
    LocalChange, LocalChanges, MAX_SHARED_FILE_BYTES, local_changes_off_runtime,
    plain_changes_off_runtime,
};
use crate::digests::Digests;
use crate::error::RemoteError;
use crate::merge::{FileMerge, merge_file};
use crate::provider::{
    ChangeKind, CompareResult, HeadProbe, OpenProposalRef, OriginSpec, ProposalRequest,
    ProposalState, Provider, TreeContent, TreeWrite, UpstreamChange, git_blob_sha,
};
use crate::state::{
    self, BaseStamp, BranchKept, Conflict, DirectRefusal, DirectShare, KeptKind, OriginState,
    Proposal, ProposalStatus, ProposedChange, ProposedFile, QueuedBranch, RetireWhy,
};

/// Above this many changed files (after subpath filtering) a compare is
/// abandoned for a whole-tree tarball diff, matching the provider's own
/// pagination ceiling. A compare that reports truncation takes the same path
/// regardless of count.
const MAX_COMPARE_FILES: usize = 50;

/// What [`subscribe`] wrote when it connected a domain to its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscribeReport {
    /// The commit the domain was subscribed at, now the base snapshot.
    pub base_commit: String,
    /// How many files were written to the working tree (for an adopted
    /// target, only the upstream files that had no local counterpart).
    pub files_written: usize,
    /// How many extracted upstream files are engrams (`.md`).
    pub engrams: usize,
    /// Upstream files skipped for exceeding [`MAX_SHARED_FILE_BYTES`], each
    /// with its size in bytes.
    pub skipped_large: Vec<(String, u64)>,
    /// Whether the target already held files and was connected in place.
    pub adopted: bool,
    /// How many local files differ from the new base snapshot right after
    /// subscribing: kept local edits plus local-only files, all shareable or
    /// updatable through the ordinary flows. Counted the way
    /// [`OriginStatusReport::local_changes`] is, real work only, so a directory
    /// index the local generator will rewrite anyway is not reported as kept
    /// work. Always 0 for a fresh download.
    pub local_changes: usize,
}

/// What [`pull`] did to bring a domain up to date with its origin.
#[derive(Debug, Clone, PartialEq)]
pub struct PullReport {
    /// True when the origin had nothing new: no files were written.
    pub up_to_date: bool,
    /// Domain-relative paths written or deleted from upstream this pull,
    /// including clean three-way merges.
    pub applied: Vec<String>,
    /// The subset of `applied` that went through a real three-way text merge
    /// rather than a plain take of upstream content.
    pub merged: Vec<String>,
    /// Conflicts recorded for the first time this pull.
    pub conflicts: Vec<Conflict>,
    /// Proposals whose status changed this pull, as `(number, new status)`.
    pub proposals: Vec<(u64, ProposalStatus)>,
    /// Upstream files skipped for exceeding [`MAX_SHARED_FILE_BYTES`], each
    /// with its size in bytes.
    pub skipped_large: Vec<(String, u64)>,
    /// True when the base commit was unreachable upstream and the domain was
    /// re-baselined onto the current head.
    pub re_baselined: bool,
}

/// A snapshot of where a domain stands relative to its origin, for status
/// displays.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginStatusReport {
    /// The repository this domain tracks, `owner/name`.
    pub repo: String,
    /// The branch this domain tracks.
    pub branch: String,
    /// The base commit the domain is currently synced to.
    pub base_commit: String,
    /// Whether the branch has moved ahead of the base commit, or `None` when
    /// the origin was not probed (offline mode).
    pub behind: Option<bool>,
    /// How many local working-tree changes stand against the base snapshot,
    /// counting only real work: a refreshed directory index is derived from the
    /// files beside it, so it never on its own makes a domain look like it has
    /// something to say.
    pub local_changes: usize,
    /// Working-tree files skipped for exceeding [`MAX_SHARED_FILE_BYTES`],
    /// each with its size in bytes.
    pub skipped_large: Vec<(String, u64)>,
    /// Share proposals still open for review.
    pub open_proposals: Vec<Proposal>,
    /// Share proposals closed without merging.
    pub declined_proposals: Vec<Proposal>,
    /// Numbers of proposals this domain knows have merged but has not pulled
    /// in yet.
    ///
    /// A [`status`] with a probe flips a record to [`ProposalStatus::Merged`]
    /// without consuming it - consumption stays [`pull`]'s job - so the record
    /// sits in state, in neither list above, until the next pull moves it to
    /// history. Reported by number rather than as records because the one
    /// thing a caller does with it is recognize a number: a merged proposal
    /// cannot be withdrawn, and [`withdraw`] says so in those words rather
    /// than claiming the number does not exist.
    pub merged_unconsumed: Vec<u64>,
    /// Conflicts still waiting to be resolved.
    pub conflicts: Vec<Conflict>,
    /// When the branch was last checked for new upstream commits.
    pub last_checked: Option<Stamp>,
    /// Numbers of open proposals whose live branch head no longer matches the
    /// recorded head_commit: a reviewer amended the branch. Empty when the
    /// live list was not consulted (offline, no probe, or the list call
    /// failed and status degraded to local state).
    pub amended_upstream: Vec<u64>,
    /// The stack number linking this domain's open chain on the forge, `None`
    /// when nothing is stacked (zero or one open layer, the fallback path, or
    /// a chain whose link is still owed).
    pub stack_number: Option<u64>,
    /// Numbers of Declined layers that still carry open layers above them: the
    /// chain is wedged on them, and the next share or withdrawal repairs it
    /// (see [`crate::state::OriginState::proposals`] for the bottom-to-top
    /// order this walks).
    pub stack_wedged: Vec<u64>,
    /// Whether a chain repair was interrupted and is still owed. The next
    /// stacked share or withdrawal finishes it before its own work.
    pub repair_pending: bool,
    /// Whether a stack link this machine owes the forge is still unpaid: every
    /// pull request exists, they are simply not grouped. A status with a probe
    /// tries to settle it first, so this reads false once the retry lands.
    pub stack_link_pending: bool,
    /// Direct commits this machine put on the connected branch, newest first,
    /// from [`crate::state::OriginState::direct_shares`].
    pub direct_shares: Vec<DirectShare>,
    /// The refusals of a direct commit this machine recorded, at most one per
    /// login, empty while direct commits work or were never tried. Every
    /// login's is here: the layer above knows who is asking and whether the
    /// domain still shares directly, so it narrows this to what that caller
    /// may read.
    pub direct_refused: Vec<DirectRefusal>,
    /// Share branches Crystalline keeps upstream (merged, declined or
    /// withdrawn shares), each with what kept it. Empty when nothing is kept.
    pub kept_branches: Vec<QueuedBranch>,
}

/// What [`propose`] did with a domain's local changes.
#[derive(Debug, Clone, PartialEq)]
pub enum ProposeOutcome {
    /// A new pull request was opened.
    Proposed(ProposeReport),
    /// The one open proposal was updated in place: same number, same URL,
    /// a new commit on the same branch. The report's number/url/branch name
    /// the existing proposal; added/updated/deleted are the fresh change list.
    Updated(ProposeReport),
    /// Success-shaped, not an error: the team already has everything this
    /// domain knows, so there was nothing to open a pull request for.
    NothingToShare {
        /// Working-tree files skipped for exceeding
        /// [`MAX_SHARED_FILE_BYTES`], each with its size in bytes.
        skipped_large: Vec<(String, u64)>,
    },
    /// A reviewer pushed commits onto the proposal branch; nothing was
    /// written. The caller relays the guidance: let the reviewer finish
    /// (merge on GitHub) or withdraw and re-share.
    ProposalDiverged {
        /// The open proposal's number.
        number: u64,
        /// The web URL a human reviews the proposal at.
        url: String,
        /// The branch a reviewer moved out from under us.
        branch: String,
    },
    /// A direct share landed: one commit on the connected branch, no proposal.
    Committed(CommitReport),
    /// The branch refused this share's direct commit while a refusal was
    /// recorded, and the same commit opened a proposal instead.
    FellBack {
        /// The proposal the commit opened.
        report: ProposeReport,
        /// The connected branch that refused the commit.
        refused_branch: String,
    },
    /// A share refused because a proposal is still open; nothing was written.
    /// `own` says whose: the acting login's own proposal blocks a direct
    /// share (merge or withdraw it first), and another login's proposal
    /// blocks a share that would go into it (share again once it is merged
    /// or closed).
    ProposalOpen {
        /// The open proposal's number.
        number: u64,
        /// The web URL a human reviews the proposal at.
        url: String,
        /// The open proposal's title.
        title: String,
        /// Whether the open proposal is the acting login's own.
        own: bool,
    },
    /// The branch's rules do not accept direct commits; nothing landed.
    BranchProtected {
        /// The branch the rule guards.
        branch: String,
        /// The forge's own sentence naming the rule.
        message: String,
        /// Whether the same changes may be shared as a proposal instead. False
        /// while only another login's proposals are open here: a proposal
        /// share would answer [`ProposeOutcome::ProposalOpen`], so it is not
        /// offered.
        offers_proposal: bool,
    },
    /// The branch moved twice while the share was prepared (or once, under a
    /// pinned pull); nothing landed and nothing local changed beyond what the
    /// pulls applied.
    BranchMoved {
        /// The branch that moved.
        branch: String,
    },
}

/// What [`propose`] did when it opened a pull request from local changes.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposeReport {
    /// The web URL a human reviews the proposal at.
    pub url: String,
    /// The proposal number.
    pub number: u64,
    /// The branch carrying the proposed commits.
    pub branch: String,
    /// Domain-relative paths of files added by the proposal.
    pub added: Vec<String>,
    /// Domain-relative paths of files modified by the proposal.
    pub updated: Vec<String>,
    /// Domain-relative paths of files deleted by the proposal.
    pub deleted: Vec<String>,
    /// Working-tree files skipped for exceeding [`MAX_SHARED_FILE_BYTES`],
    /// each with its size in bytes.
    pub skipped_large: Vec<(String, u64)>,
    /// A one-line, human-readable summary of the change mix (also the first
    /// line of the generated proposal body, when the caller supplies no
    /// description of their own).
    pub summary: String,
    /// The stack number linking this proposal's chain on the forge. `None`
    /// off the stacked path, and `None` on a stacked layer whose linking call
    /// failed (the chain is degraded, which
    /// [`crate::state::OriginState::stack_link_pending`] carries).
    pub stack_number: Option<u64>,
    /// Where this proposal sits in the open chain, as `(position, open
    /// layers)` with a 1-based position. `None` off the stacked path.
    pub stack_position: Option<(usize, usize)>,
}

/// What a direct share did: [`ProposeReport`] minus the proposal fields.
#[derive(Debug, Clone, PartialEq)]
pub struct CommitReport {
    /// The commit's sha on the forge.
    pub sha: String,
    /// The commit's web address, from [`Provider::commit_url`].
    pub url: Option<String>,
    /// The connected branch the commit landed on.
    pub branch: String,
    /// Domain-relative paths of files the commit added.
    pub added: Vec<String>,
    /// Domain-relative paths of files the commit modified.
    pub updated: Vec<String>,
    /// Domain-relative paths of files the commit deleted.
    pub deleted: Vec<String>,
    /// Working-tree files skipped for exceeding [`MAX_SHARED_FILE_BYTES`],
    /// each with its size in bytes.
    pub skipped_large: Vec<(String, u64)>,
    /// The one-line summary, as `generate_summary_line` writes it.
    pub summary: String,
    /// Whether this commit cleared the refusal recorded for the acting login:
    /// direct commits work for that login again.
    pub refusal_cleared: bool,
}

/// The refusal a direct domain answers a named proposal with: there is no
/// proposal to amend, because a share here commits onto the branch.
pub const DIRECT_NO_AMEND: &str = "this domain shares directly (sharing: direct in its MANIFEST), so there is no proposal to amend; leave proposal out";

/// What [`withdraw`] did with a declined or still-open proposal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WithdrawReport {
    /// The proposal that was withdrawn.
    pub number: u64,
    /// True when a live pull request was closed on the forge (an Open
    /// proposal); false for a Declined one, already closed by a reviewer.
    pub closed: bool,
    /// Domain-relative paths restored to base-tree content (revert only): a
    /// proposed `Modified` or `Deleted` file whose local copy still matched
    /// what was proposed.
    pub restored: Vec<String>,
    /// Domain-relative paths deleted (a proposed `Added` file whose local
    /// copy still matched what was proposed; revert only).
    pub deleted: Vec<String>,
    /// Paths left untouched because the local file diverged since sharing:
    /// newer work is never destroyed.
    pub skipped_diverged: Vec<String>,
    /// Paths a revert could not restore because their pre-share content is
    /// nowhere to be had: the trunk snapshot never carried the file (a layer
    /// below the withdrawn one added it) and that layer's record names no blob
    /// to fetch it back from, or the fetch itself failed. The path is left
    /// exactly as it stands rather than failing the withdrawal.
    pub skipped_reverts: Vec<String>,
    /// Paths a revert left alone because they lie in the domain's Reflection
    /// folder and the Reflection is in effect: the files there are pages now,
    /// and a revert never writes into the Reflection. A share made while the
    /// switch was still pending carried them as engrams.
    pub skipped_reflection: Vec<String>,
    /// True when the chain around the withdrawn layer was repaired: the stack
    /// was dissolved and, where two layers survived, recreated, with every
    /// layer above the hole replayed onto the one below it.
    pub repaired: bool,
    /// The NEW stack number a repair's recreate allocated, `None` when no
    /// stack was recreated (fewer than two survivors, or no repair at all).
    /// A dissolve plus recreate never keeps the old number: stack numbers come
    /// off the same sequence as issue and pull request numbers.
    pub restacked: Option<u64>,
}

/// How to settle one recorded conflict, passed to [`resolve`].
#[derive(Debug, Clone, Copy)]
pub enum Resolution<'a> {
    /// Keep the local copy: the working tree is left untouched, an ordinary
    /// local change against the advanced base, shareable on the next
    /// `propose`.
    Mine,
    /// Take upstream's copy: writes the recorded upstream content, or
    /// deletes the local file when upstream had none (an `EditDelete`
    /// conflict).
    Theirs,
    /// Write this caller-supplied content as the resolved merge.
    Merged(&'a [u8]),
}

/// What [`resolve`] did with one conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveReport {
    /// The domain-relative path that was resolved.
    pub resolved: String,
    /// How many conflicts remain open after this one.
    pub remaining: usize,
}

/// One upstream change to integrate, already normalized to a domain-relative
/// path. `content` is the new content, or `None` when upstream removed the
/// file.
struct UpstreamEdit {
    path: String,
    content: Option<Vec<u8>>,
}

/// Connects a domain to its origin for the first time: downloads the tracked
/// subtree at the branch head, records it as the base snapshot and saves a
/// fresh [`OriginState`].
///
/// The origin must look like a domain (a `MANIFEST.md` at the subtree root),
/// checked before anything is written, so a rejected subscribe leaves the
/// disk untouched. An absent or empty `domain_root` receives the full tree; a
/// non-empty one is adopted in place: only upstream files with no local
/// counterpart are materialized and no local file is ever overwritten or
/// deleted, so an existing file that differs from the origin simply becomes
/// an ordinary local change against the new base, ready to share or update.
///
/// `reflection` answers the domain's Reflection mode in effect at its root,
/// asked once the tree is materialized, so the count of local changes an
/// adoption reports agrees with the change list: while a switch is pending
/// the engrams under `reflections/` are changes like any other. This crate
/// cannot read the index the mode is decided from, so the caller hands in
/// how ([`declared_reflection_mode`] when it has nothing better).
///
/// A fresh subscribe carries no proposals, so it ends by pruning every copy
/// of a proposed file an earlier subscription left in the state folder.
pub async fn subscribe(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    reflection: fn(&Path) -> crystalline_core::ReflectionMode,
) -> Result<SubscribeReport, RemoteError> {
    let result = subscribe_inner(provider, spec, domain_root, state_dir, reflection).await;
    prune_proposed_copies_after(state_dir);
    result
}

/// The body of [`subscribe`], before its prune.
async fn subscribe_inner(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    reflection: fn(&Path) -> crystalline_core::ReflectionMode,
) -> Result<SubscribeReport, RemoteError> {
    // An unconditional probe (no etag) must report a concrete head; only a
    // conditional probe can answer Unchanged, so an Unchanged here is a
    // provider contract violation rather than a real state.
    let (head, etag) = match provider.branch_head(spec, None).await? {
        HeadProbe::Changed { head, etag } => (head, etag),
        HeadProbe::Unchanged => {
            return Err(RemoteError::api(
                0,
                "the origin reported no branch head for an unconditional probe".to_string(),
            ));
        }
    };

    let bytes = provider.tarball(spec, &head).await?;
    let (extracted, skipped_large) = extract_tarball(&bytes, spec.subpath.as_deref())?;

    // A domain is defined by a MANIFEST.md at its root; without one the target
    // is not something to subscribe to, and nothing is written. The tarball
    // is already in hand, so a MANIFEST.md living one folder down is a fact
    // this refusal already holds rather than something the caller has to
    // guess and retry into.
    if !extracted.contains_key("MANIFEST.md") {
        let (candidates, more_candidates) =
            manifest_candidates(&extracted, spec.subpath.as_deref());
        return Err(RemoteError::NotADomain {
            repo: spec.repo.clone(),
            path: spec.subpath.clone(),
            candidates,
            more_candidates,
        });
    }

    // Materialize the out-of-subtree artifact mirror from the same tarball,
    // driven by the MANIFEST's own provisioning decls at the fetched commit.
    // Done before a working-tree byte is written so a decl escaping the
    // repository root fails the whole subscribe with the disk untouched, the
    // same fail-before-write stance the MANIFEST check above takes.
    let manifest_source = extracted
        .get("MANIFEST.md")
        .and_then(|bytes| std::str::from_utf8(bytes).ok());
    write_artifact_mirror(state_dir, spec.subpath.as_deref(), manifest_source, &bytes)?;

    let adopted = domain_root.exists()
        && std::fs::read_dir(domain_root)
            .map_err(|e| working_tree_error(domain_root, e))?
            .next()
            .is_some();

    // One pass writes the base snapshot and stamps the manifest from the same
    // bytes, so the base is never read back. The working tree only receives
    // upstream files that do not exist locally: on a fresh target that is the
    // whole tree, on an adopted one every local file stays exactly as it was.
    //
    // **"Do not exist locally" is `exists()` at the upstream spelling, and on
    // a case-sensitive filesystem that is not the same question as "is this
    // engram already here".** Adopting a folder that holds `notes.md` while
    // the origin holds `Notes.md` writes the origin's copy beside the local
    // one, and the domain ends up with two files where its owner means one.
    // Not silently, at least: the next detection sees two disk paths folding
    // to one name, declines to adopt either, and reports the local spelling as
    // an addition, so the extra file is visible rather than confused with the
    // tracked one - and what is written is a file the origin really carries,
    // never a snapshot copy over work somebody moved on from.
    //
    // It is not fixed here because there is nothing to fix it with. A base
    // snapshot is what carries recorded-to-disk spellings, and this is the
    // operation that creates the first one; `detect_local_changes` against an
    // empty base reports every file as an addition and adopts nothing. Making
    // this site answer the folded question would take a walk of the working
    // tree before the loop that returns its paths indexed by folded name -
    // the walk `detect_local_changes` already performs, with its case pass run
    // against the extracted tree instead of a base - handed in here so the
    // existence test could consult it. That is a new function rather than a
    // new argument, which is why it is named rather than written.
    let mut files = BTreeMap::new();
    let mut lf_digests = BTreeMap::new();
    let mut files_written = 0usize;
    for (rel, content) in &extracted {
        let wt_path = checked_working_path(state_dir, domain_root, rel)?;
        if !wt_path.exists() {
            write_pulled_file(&wt_path, content)?;
            files_written += 1;
        }
        state::write_base_file(state_dir, rel, content)?;
        files.insert(rel.clone(), stamp(content));
        if let Some(digest) = state::lf_digest(rel, content) {
            lf_digests.insert(rel.clone(), digest);
        }
    }

    let engrams = extracted.keys().filter(|p| is_engram_path(p)).count();
    let local_changes = if adopted {
        local_changes_off_runtime(
            domain_root,
            files.clone(),
            state_dir,
            reflection(domain_root),
            Digests::Exact,
        )
        .await?
        .substantive_count()
    } else {
        0
    };

    let mut origin_state = OriginState::new(spec.repo.clone(), spec.branch.clone());
    origin_state.base_commit = head.clone();
    origin_state.ref_etag = etag;
    origin_state.last_checked = Some(time::now());
    origin_state.files = files;
    origin_state.lf_digests = lf_digests;
    origin_state.save(state_dir)?;

    Ok(SubscribeReport {
        base_commit: head,
        files_written,
        engrams,
        skipped_large,
        adopted,
        local_changes,
    })
}

/// Where the files of `base` lie on this disk: a detection asked for its
/// spellings ([`LocalChanges::disk_path`]) rather than for what to share.
async fn files_on_disk(
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
) -> Result<LocalChanges, RemoteError> {
    let reflection = declared_reflection_mode(domain_root);
    plain_changes_off_runtime(domain_root, base.clone(), reflection, Digests::Exact).await
}

/// The Reflection mode the MANIFEST at `root` declares, read without the
/// index: `reflection: on` reads as in effect even while engrams still wait
/// under `reflections/`. For a caller of [`subscribe`] with no way to ask
/// the pending check.
pub fn declared_reflection_mode(root: &Path) -> crystalline_core::ReflectionMode {
    crystalline_core::ReflectionMode::declared(crystalline_core::reflection_at(root))
}

/// Above this many candidates a `NotADomain` refusal stops listing and starts
/// counting instead; five is plenty to let a caller pick the right one.
const MAX_MANIFEST_CANDIDATES: usize = 5;

/// Finds every MANIFEST.md an extraction actually holds, for the
/// [`RemoteError::NotADomain`] refusal: no second request, just a scan of the
/// tree that already failed the root check. Shallowest first, then lexical;
/// capped at [`MAX_MANIFEST_CANDIDATES`] with the overflow counted rather than
/// silently dropped.
///
/// `extracted` is keyed relative to whatever was requested (the repository
/// root when `subpath` is `None`, that subtree when it is `Some`), so a hit
/// found one level under an empty subpath is itself the value to retry with,
/// while a hit under a requested subpath needs that subpath folded back in:
/// the value a retry passes is always repository-relative, never relative to
/// the failed attempt.
fn manifest_candidates(
    extracted: &BTreeMap<String, Vec<u8>>,
    subpath: Option<&str>,
) -> (Vec<String>, usize) {
    let mut found: Vec<(usize, String)> = extracted
        .keys()
        .filter_map(|key| {
            let dir = key.strip_suffix("/MANIFEST.md")?;
            let depth = dir.matches('/').count();
            let full = match subpath {
                Some(base) if !base.is_empty() => format!("{base}/{dir}"),
                _ => dir.to_string(),
            };
            Some((depth, full))
        })
        .collect();
    found.sort();
    let more = found.len().saturating_sub(MAX_MANIFEST_CANDIDATES);
    let candidates = found
        .into_iter()
        .take(MAX_MANIFEST_CANDIDATES)
        .map(|(_, path)| path)
        .collect();
    (candidates, more)
}

/// Brings an already-connected domain up to date with its origin.
///
/// The algorithm, in order: probe the branch; if it has not moved, only
/// refresh open proposals and return. Otherwise refresh open proposals first
/// (so one that just merged can override the merge below), compute the
/// upstream change set (via compare, or a tarball diff when compare is
/// truncated or huge, or re-baseline when the base commit is gone), three-way
/// merge each change into the working tree, record conflicts, advance the base
/// snapshot over every processed path (conflicted ones included) and consume
/// any merged proposals.
///
/// One kind of upstream change is deliberately not merged: a generated
/// directory index (`index.md`). Its stamp is advanced like any other file's,
/// so a share can carry the local generator's listing upstream and the
/// repository converges, but the file on disk is left exactly as the generator
/// wrote it. So an index whose local content differs from its recorded stamp is
/// the expected steady state here rather than drift, it never appears in
/// [`PullReport::applied`], and it can never raise a conflict.
///
/// Consuming a merged layer is also what puts a stacked chain back together
/// after the forge moved it: merging one layer rebases every layer above it,
/// so once the merge is in history `adopt_rebased_layers` takes each
/// survivor's new head where the move carried none of that layer's own work.
/// Without that a plain merge would leave the whole chain looking amended.
///
/// A consumed merge's branch is queued in the same save, and deleted once
/// every open pull request based on it was moved to the branch the share
/// merged into (`retire_branches`). This is [`pull_with`] running
/// that cleanup.
pub async fn pull(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
) -> Result<PullReport, RemoteError> {
    pull_with(provider, spec, domain_root, state_dir, BranchCleanup::Run).await
}

/// Whether a pull runs the branch cleanup (`retire_branches`)
/// or leaves the queue for a later pull.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchCleanup {
    /// Move the pull requests off every queued branch and delete it.
    Run,
    /// Queue a consumed merge's branch and touch nothing on the forge: what a
    /// share preview's pull does, since a preview makes no provider write.
    Defer,
}

/// [`pull`], with the branch cleanup run or deferred as `cleanup`
/// says. Everything else is the same pull.
///
/// A pull ends by pruning the copies of proposed files to what the records it
/// saved still carry: a merged layer's content is in the base snapshot now,
/// and a declined one is no longer in the tip.
pub async fn pull_with(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    cleanup: BranchCleanup,
) -> Result<PullReport, RemoteError> {
    let result = pull_with_inner(provider, spec, domain_root, state_dir, cleanup).await;
    prune_proposed_copies_after(state_dir);
    result
}

/// The body of [`pull_with`], before its prune.
async fn pull_with_inner(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    cleanup: BranchCleanup,
) -> Result<PullReport, RemoteError> {
    let mut state = OriginState::load(state_dir)?.ok_or_else(|| {
        RemoteError::Refused(
            "this domain has no origin state; add the domain from its origin first".to_string(),
        )
    })?;

    let (head, new_etag) = match provider
        .branch_head(spec, state.ref_etag.as_deref())
        .await?
    {
        HeadProbe::Unchanged => {
            return settle_up_to_date(provider, spec, state_dir, state, None, cleanup).await;
        }
        HeadProbe::Changed { head, etag } => (head, etag),
    };
    if head == state.base_commit {
        return settle_up_to_date(provider, spec, state_dir, state, Some(new_etag), cleanup).await;
    }

    // Refresh open proposals first so a just-merged one can override its own
    // files in the merge loop below. Every Merged record is collected,
    // however it came to be flagged, not only the ones that flipped in this
    // refresh: `status` can flip a record to Merged between pulls, and such a
    // record is un-consumed work this pull has to finish.
    let (transitions, _) = refresh_proposals(provider, spec, &mut state).await?;
    let transitions = hold_back_late_merges(
        provider,
        spec,
        &mut state,
        transitions,
        new_etag.as_deref(),
        &head,
    )
    .await;
    let merged_to_consume: Vec<Proposal> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Merged)
        .cloned()
        .collect();

    let base_commit_before = state.base_commit.clone();

    // Compute the domain-relative upstream change set, or re-baseline when the
    // base commit is no longer reachable upstream.
    let (edits, skipped_large) = match provider.compare(spec, &state.base_commit, &head).await {
        Ok(cmp) => {
            // Decide from the compare (before subpath filtering) whether the
            // artifact mirror could have moved: a change under a declared
            // out-of-subtree root, or a change to the subtree MANIFEST whose
            // decls may themselves have shifted.
            let refresh_needed = mirror_refresh_needed(&cmp, state_dir, spec.subpath.as_deref())?;
            let (edits, skipped_large, fallback_tarball) =
                upstream_edits(provider, spec, &state, &head, cmp).await?;
            // Before anything is written, under the state directory or in the
            // working tree: every file this pull may write, overwrite or
            // delete must be usable. A pull that stopped in the middle of the
            // merge loop would leave removals on disk with the base still
            // listing them, and every later share would offer those removals
            // as the user's own deletions.
            preflight_working_tree(state_dir, domain_root, &state.files, &edits)?;
            // The mirror rebuild runs before the merge loop and the base
            // advance below, so a later commit that turned a decl hostile
            // fails the whole pull with the previous mirror and base left
            // intact. The tarball fallback already fetched the bytes, so it
            // refreshes from those unconditionally; a clean compare fetches a
            // tarball of its own only when the decision above asked for it.
            match fallback_tarball {
                Some(bytes) => {
                    refresh_artifact_mirror(state_dir, spec.subpath.as_deref(), &bytes)?;
                }
                None if refresh_needed => {
                    let bytes = provider.tarball(spec, &head).await?;
                    refresh_artifact_mirror(state_dir, spec.subpath.as_deref(), &bytes)?;
                }
                None => {}
            }
            (edits, skipped_large)
        }
        Err(RemoteError::RepoNotFound { .. }) | Err(RemoteError::Api { status: 404, .. }) => {
            return rebaseline(
                provider,
                spec,
                domain_root,
                state_dir,
                state,
                head,
                new_etag,
                transitions,
                cleanup,
            )
            .await;
        }
        Err(e) => return Err(e),
    };

    let mut applied = Vec::new();
    let mut merged = Vec::new();
    let mut new_conflicts = Vec::new();

    // Removals run before writes. On a filesystem that ignores letter case,
    // an upstream rename from `notes/A.md` to `notes/a.md` names one file
    // twice; writing the new spelling first and then removing the old one
    // would remove the file just written. The same order holds for the base
    // copies below, which live on the same kind of filesystem.
    let edits = removals_first(&edits);

    for edit in &edits {
        let rel = &edit.path;
        // Whether a generated directory index rides along with a share is the
        // domain's own choice (`crystalline_core::GeneratedIndexes`), but
        // recording one is not: the origin's copy is written into the base
        // snapshot below whatever the domain declares, and is never written
        // over the file on disk. For a domain that shares its listings that is
        // what carries the delta upstream, so the repository converges on this
        // machine's listing; for one that keeps them local the row is inert,
        // because detection skips that path on both sides. Skipping the whole merge here is also
        // what keeps a diverged index structurally incapable of raising a
        // conflict: a derived file is nothing to ask a person to choose sides
        // over.
        if crystalline_core::is_index_path(rel) {
            continue;
        }
        // Only a path the base lists has a base copy. On a filesystem that
        // ignores letter case, the copy of `notes/A.md` also answers for
        // `notes/a.md`, and a case-only rename would then read as a file
        // deleted here and left alone upstream.
        let base = if state.files.contains_key(rel.as_str()) {
            state::read_base_file(state_dir, rel)?
        } else {
            None
        };
        let wt_path = checked_working_path(state_dir, domain_root, rel)?;
        let local = read_optional_file(&wt_path)?;
        let upstream = edit.content.as_deref();

        // A just-merged proposal whose recorded content hash still matches the
        // local file takes upstream unconditionally, so a reviewer's
        // amendments win over the proposed-but-unamended local copy. A user
        // who edited after sharing (hashes differ) falls through to merge.
        if proposal_override_applies(&merged_to_consume, rel, local.as_deref()) {
            match &edit.content {
                Some(bytes) => write_pulled_file(&wt_path, bytes)?,
                None => remove_working_file(&wt_path)?,
            }
            applied.push(rel.clone());
            continue;
        }

        // A markdown file the origin holds as CRLF is written locally as LF.
        // When the local file is exactly that (the base as LF), it is the
        // untouched base: merge it as the base itself, so upstream applies
        // cleanly instead of running, and being reported as, a three-way merge.
        let merge_base: Option<&[u8]> = match (base.as_deref(), local.as_deref()) {
            (Some(b), Some(l))
                if l != b
                    && upstream != Some(b)
                    && local_is_base_as_lf(state_dir, &state, rel, l) =>
            {
                Some(l)
            }
            _ => base.as_deref(),
        };

        // The evolve home is the engine's line, never a person's: when the
        // team's copy names a home and this clone holds an unshared claim of
        // its own, the team's home wins without a conflict, so two clones
        // that claimed at once do not both keep running evolve.
        let settled = if rel == "MANIFEST.md" {
            settled_manifest(merge_base, local.as_deref(), upstream)
        } else {
            None
        };
        let local_for_merge = settled.as_deref().or(local.as_deref());

        match merge_file(merge_base, local_for_merge, upstream) {
            FileMerge::Apply(bytes) => {
                write_pulled_file(&wt_path, &bytes)?;
                applied.push(rel.clone());
                if is_three_way_merge(merge_base, local_for_merge, upstream) {
                    merged.push(rel.clone());
                }
            }
            FileMerge::Delete => {
                remove_working_file(&wt_path)?;
                applied.push(rel.clone());
            }
            // The team's copy and the settled MANIFEST agree, and the file
            // on disk still holds the claim the settling dropped.
            FileMerge::Converged => {
                if let Some(bytes) = &settled {
                    write_pulled_file(&wt_path, bytes)?;
                    applied.push(rel.clone());
                }
            }
            FileMerge::Conflict(kind) => {
                // The local file is left untouched. Skip recording when an
                // identical open conflict already exists (same path, same
                // upstream commit), so a crash-and-retry cannot duplicate it.
                let already = state
                    .conflicts
                    .iter()
                    .any(|c| c.path == *rel && c.upstream_commit == head);
                if !already {
                    let id = state::new_conflict_id();
                    state::record_conflict_files(state_dir, &id, base.as_deref(), upstream)?;
                    let conflict = Conflict {
                        id,
                        path: rel.clone(),
                        kind,
                        base_commit: base_commit_before.clone(),
                        upstream_commit: head.clone(),
                        detected_at: time::now(),
                    };
                    state.conflicts.push(conflict.clone());
                    new_conflicts.push(conflict);
                }
            }
        }
    }

    // Advance the base snapshot for every processed path, conflicted paths
    // included: the conflict record preserves the pre-advance base copy, so
    // advancing here means resolving "theirs" later simply converges.
    for edit in &edits {
        match &edit.content {
            Some(bytes) => {
                state::write_base_file(state_dir, &edit.path, bytes)?;
                state.record_base(&edit.path, bytes);
            }
            None => {
                state::remove_base_file(state_dir, &edit.path)?;
                state.forget_base(&edit.path);
            }
        }
    }

    state.base_commit = head.clone();
    state.ref_etag = new_etag;
    state.last_checked = Some(time::now());

    // Consume merged proposals in memory, adopt the rebase the forge performed
    // on whatever still stands above them, then persist base advance,
    // conflicts and history together in one atomic save so a crash cannot
    // leave a merged proposal half-consumed.
    let consumed = consume_merged(&mut state);
    if !consumed.is_empty()
        && state
            .proposals
            .iter()
            .any(|p| p.status == ProposalStatus::Open)
    {
        adopt_rebased_layers(provider, spec, &mut state).await;
    }
    state.save(state_dir)?;

    // Branch cleanup, after the state is durable.
    if cleanup == BranchCleanup::Run {
        retire_branches(provider, spec, &mut state, state_dir).await;
    }

    Ok(PullReport {
        up_to_date: false,
        applied,
        merged,
        conflicts: new_conflicts,
        proposals: transitions,
        skipped_large,
        re_baselined: false,
    })
}

/// Keep a proposal this refresh found merged in the chain, as open, when
/// `main` may have taken the merge after this pull read it at `head`.
///
/// The head is read before the proposal states, so a merge that lands between
/// the two reads is a Merged record over a base that does not hold it, and
/// every reader of history takes a merged record's files to be in the base:
/// the convergence pass would settle a draft against the team's text from
/// before the merge. So `main` is read once more, only when this refresh found
/// a merge. Still at `head`, the merge is in it. Moved, or unreadable, the
/// record stays open and out of the transitions, and the next pull finds it
/// merged again with a head read after the merge.
async fn hold_back_late_merges(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
    transitions: Vec<(u64, ProposalStatus)>,
    etag: Option<&str>,
    head: &str,
) -> Vec<(u64, ProposalStatus)> {
    let merged: Vec<u64> = transitions
        .iter()
        .filter(|(_, status)| *status == ProposalStatus::Merged)
        .map(|(number, _)| *number)
        .collect();
    if merged.is_empty() {
        return transitions;
    }
    let still = match provider.branch_head(spec, etag).await {
        Ok(HeadProbe::Unchanged) => true,
        Ok(HeadProbe::Changed { head: now, .. }) => now == head,
        Err(e) => {
            tracing::debug!("reading the head again after a merge failed: {e}");
            false
        }
    };
    if still {
        return transitions;
    }
    for prop in state
        .proposals
        .iter_mut()
        .filter(|prop| merged.contains(&prop.number))
    {
        prop.status = ProposalStatus::Open;
    }
    transitions
        .into_iter()
        .filter(|(number, _)| !merged.contains(number))
        .collect()
}

/// Moves every Merged record out of the chain and into history, queues its
/// branch in [`OriginState::retire_queue`] for [`retire_branches`]
/// to delete once the caller's state is durable, and returns the records.
///
/// The one rule beyond the move: when the last open layer leaves this way, the
/// stack number goes with it. A number naming a chain with nothing open in it
/// names nothing, and leaving it behind would have the next share dissolve a
/// stack that is already finished.
fn consume_merged(state: &mut OriginState) -> Vec<Proposal> {
    let merged: Vec<Proposal> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Merged)
        .cloned()
        .collect();
    if merged.is_empty() {
        return merged;
    }
    // Where each one went, read off the chain before it leaves: the branch is
    // queued for [`retire_branches`] in the same save as the move.
    for prop in &merged {
        let onto = merged_into(state, prop.number);
        queue_retired(state, prop, RetireWhy::Merged, onto);
    }
    state
        .proposals
        .retain(|p| p.status != ProposalStatus::Merged);
    for prop in &merged {
        state.push_history(prop.clone());
    }
    if !state
        .proposals
        .iter()
        .any(|p| p.status == ProposalStatus::Open)
    {
        state.stack_number = None;
    }
    merged
}

/// The branch a merged layer merged into: the nearest layer below it that is
/// still open, else the branch the domain tracks. The walk [`repair_chain`]
/// makes to pick a survivor's new base. The same walk names where a declined
/// layer's pull requests belong, read before the record leaves the chain.
fn merged_into(state: &OriginState, number: u64) -> String {
    state
        .proposals
        .iter()
        .position(|p| p.number == number)
        .and_then(|index| {
            state.proposals[..index]
                .iter()
                .rev()
                .find(|p| p.status == ProposalStatus::Open)
                .map(|p| p.branch.clone())
        })
        .unwrap_or_else(|| state.branch.clone())
}

/// Queues `prop`'s branch for [`retire_branches`], once: a branch already in
/// the queue (a withdraw tried again after its revert failed) keeps the entry
/// it has.
fn queue_retired(state: &mut OriginState, prop: &Proposal, why: RetireWhy, onto: String) {
    if state
        .retire_queue
        .iter()
        .any(|entry| entry.branch == prop.branch)
    {
        return;
    }
    state.retire_queue.push(QueuedBranch {
        number: prop.number,
        branch: prop.branch.clone(),
        onto,
        why,
        kept: None,
    });
}

/// Where a withdrawn layer's pull requests belong: the nearest open layer
/// below it, read before any call, else the branch the domain tracks.
fn withdrawn_onto(state: &OriginState, below: &[Proposal]) -> String {
    below
        .last()
        .map(|layer| layer.branch.clone())
        .unwrap_or_else(|| state.branch.clone())
}

/// What the pass did with one queued branch.
enum Retired {
    /// The branch is gone upstream: deleted now, or found gone by a probe.
    Gone,
    /// It stays queued; `kept` says why when there is anything to say.
    Stays,
}

/// Deletes every queued share branch nothing uses any more (issues 113 and
/// 114).
///
/// Deleting a branch closes every open pull request based on it, and the forge
/// will not reopen one. So a merged share's pull requests are moved to the
/// branch it merged into first, title and body untouched, and a declined or
/// withdrawn share's are never moved: that would change what they propose, so
/// their branch waits until they are closed or moved by hand. A branch another
/// open pull request of this repository comes from waits too. One listing per
/// pass, and none when nothing is queued. Never fails the pull: the queue is
/// already durable.
///
/// Entries are worked dependents first: an entry bound for another queued
/// entry's branch goes before it, so the listing already shows every pull
/// request the dependent moved onto that branch. A merged share's branch that
/// is really gone (deleted now, or found gone by a probe) passes its own `onto`
/// to every entry bound for it, because its commits are in that `onto`. A
/// declined or withdrawn share's branch never does, gone or not: its commits
/// are nowhere else, so an entry bound for it keeps pointing at it, its next
/// move fails and it is kept as `target_gone`, for a person to move or close
/// the pull request by hand.
async fn retire_branches(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
    state_dir: &Path,
) {
    if state.retire_queue.is_empty() {
        return;
    }
    let mut open = match provider.list_open_proposals(spec).await {
        Ok(open) => open,
        Err(e) => {
            // Nothing is moved, probed or deleted without a listing. A notice
            // that is about the branch itself stays as it is.
            let reason = e.to_string();
            for entry in &mut state.retire_queue {
                if !matches!(
                    entry.kept_kind(),
                    Some(KeptKind::TargetGone | KeptKind::DeleteRefused)
                ) {
                    entry.kept = Some(BranchKept {
                        blocked_by: None,
                        reason: reason.clone(),
                        kind: KeptKind::Base,
                    });
                }
            }
            save_cleanup(state, state_dir);
            return;
        }
    };
    let mut pending = dependents_first(std::mem::take(&mut state.retire_queue));
    let mut worked: Vec<QueuedBranch> = Vec::new();
    while !pending.is_empty() {
        let mut entry = pending.remove(0);
        match retire_one(provider, spec, &mut open, &mut entry, &worked, &pending).await {
            Retired::Gone => follow_retired(&entry, worked.iter_mut().chain(pending.iter_mut())),
            Retired::Stays => worked.push(entry),
        }
    }
    state.retire_queue = worked;
    save_cleanup(state, state_dir);
}

/// The queue in working order: an entry is taken only once no other entry
/// still to be worked is bound for its branch. `onto` always points down the
/// chain, so there is always one to take; ties keep queue order.
fn dependents_first(mut queue: Vec<QueuedBranch>) -> Vec<QueuedBranch> {
    let mut ordered = Vec::with_capacity(queue.len());
    while !queue.is_empty() {
        let next = queue
            .iter()
            .position(|entry| !queue.iter().any(|other| other.onto == entry.branch))
            .unwrap_or(0);
        ordered.push(queue.remove(next));
    }
    ordered
}

/// One queued branch through the rules, in the spec's order. `worked` and
/// `pending` are the other entries, for the awaited check.
async fn retire_one(
    provider: &dyn Provider,
    spec: &OriginSpec,
    open: &mut [OpenProposalRef],
    entry: &mut QueuedBranch,
    worked: &[QueuedBranch],
    pending: &[QueuedBranch],
) -> Retired {
    // A delete GitHub refused for good is never sent again: a later pass only
    // asks whether the branch is gone by now.
    if entry.kept_kind() == Some(KeptKind::DeleteRefused) {
        return match provider.branch_ref(spec, &entry.branch).await {
            Ok(None) => Retired::Gone,
            _ => Retired::Stays,
        };
    }
    // The share's own pull request never keeps its branch: the listing can
    // still show it open right after `withdraw` closed it.
    let own = entry.number;
    let head = open
        .iter()
        .filter(|pr| pr.number != own && pr.branch == entry.branch)
        .filter(|pr| {
            pr.head_repo
                .as_deref()
                .is_some_and(|repo| repo.eq_ignore_ascii_case(&spec.repo))
        })
        .map(|pr| pr.number)
        .min();
    if let Some(number) = head {
        entry.kept = Some(BranchKept {
            blocked_by: Some(number),
            reason: String::new(),
            kind: KeptKind::Head,
        });
        return Retired::Stays;
    }
    let based = open
        .iter()
        .filter(|pr| pr.number != own && pr.base == entry.branch)
        .map(|pr| pr.number)
        .min();
    match entry.why {
        RetireWhy::Declined | RetireWhy::Withdrawn => {
            if let Some(number) = based {
                entry.kept = Some(BranchKept {
                    blocked_by: Some(number),
                    reason: String::new(),
                    kind: KeptKind::Base,
                });
                return Retired::Stays;
            }
            // A merged entry's pull request still has to move onto this
            // branch: deleting it now would send that move somewhere that
            // lacks this share's commits. Whatever kept the merged entry
            // (a head too), a pull request still based on its branch has not
            // moved yet.
            let waiting = worked
                .iter()
                .chain(pending.iter())
                .filter(|other| other.why == RetireWhy::Merged && other.onto == entry.branch)
                // A refused delete is never retried and its pull requests are
                // never moved again, so none of them waits for this branch.
                .filter(|other| other.kept_kind() != Some(KeptKind::DeleteRefused))
                .flat_map(|other| {
                    open.iter()
                        .filter(move |pr| pr.number != other.number && pr.base == other.branch)
                })
                .map(|pr| pr.number)
                .min();
            if let Some(number) = waiting {
                entry.kept = Some(BranchKept {
                    blocked_by: Some(number),
                    reason: String::new(),
                    kind: KeptKind::Awaited,
                });
                return Retired::Stays;
            }
        }
        RetireWhy::Merged if entry.kept_kind() == Some(KeptKind::TargetGone) => {
            // Its target is gone: never retried, only watched until the last
            // pull request based on it is closed or moved by hand.
            if let (Some(number), Some(kept)) = (based, entry.kept.as_mut()) {
                kept.blocked_by = Some(number);
                return Retired::Stays;
            }
        }
        RetireWhy::Merged => {
            if let Some(kept) = retarget(provider, spec, open, entry).await {
                entry.kept = Some(kept);
                return Retired::Stays;
            }
        }
    }
    delete_or_probe(provider, spec, entry).await
}

/// Moves every open pull request based on a merged entry's branch to its
/// `onto`, following each move in `open`. `None` when nothing is left on the
/// branch; otherwise why it stays. On the first failed move the target is
/// probed: a target that is gone stops every further move for this entry.
async fn retarget(
    provider: &dyn Provider,
    spec: &OriginSpec,
    open: &mut [OpenProposalRef],
    entry: &QueuedBranch,
) -> Option<BranchKept> {
    let mut blocker: Option<BranchKept> = None;
    for pr in open
        .iter_mut()
        .filter(|pr| pr.number != entry.number && pr.base == entry.branch)
    {
        match provider
            .update_proposal(spec, pr.number, None, None, Some(&entry.onto))
            .await
        {
            // Followed in the list too, so a later entry in this same pass
            // that deletes `onto` sees the pull request standing on it.
            Ok(()) => pr.base = entry.onto.clone(),
            Err(e) if blocker.is_none() => {
                let gone = matches!(provider.branch_ref(spec, &entry.onto).await, Ok(None));
                blocker = Some(BranchKept {
                    blocked_by: Some(pr.number),
                    reason: e.to_string(),
                    kind: if gone {
                        KeptKind::TargetGone
                    } else {
                        KeptKind::Base
                    },
                });
                if gone {
                    break;
                }
            }
            Err(_) => {}
        }
    }
    blocker
}

/// Deletes an entry's branch. A failed delete is probed: a branch that is gone
/// is gone, a temporary failure is retried quietly on the next sync, and a
/// permanent one is named and never sent again.
async fn delete_or_probe(
    provider: &dyn Provider,
    spec: &OriginSpec,
    entry: &mut QueuedBranch,
) -> Retired {
    let Err(e) = provider.delete_branch(spec, &entry.branch).await else {
        return Retired::Gone;
    };
    match provider.branch_ref(spec, &entry.branch).await {
        Ok(None) => Retired::Gone,
        Ok(Some(_)) if !e.is_temporary() => {
            entry.kept = Some(BranchKept {
                blocked_by: None,
                reason: e.to_string(),
                kind: KeptKind::DeleteRefused,
            });
            Retired::Stays
        }
        _ => {
            entry.kept = None;
            Retired::Stays
        }
    }
}

/// A merged share's branch that is really gone passes its own `onto` to every
/// entry bound for it; a declined or withdrawn share's never does (see
/// [`retire_branches`]). A merged entry's notice about the old target (`base`,
/// `target_gone`) goes with it; a notice about the entry's own branch (`head`,
/// `delete_refused`, `awaited`, and `base` on a declined or withdrawn entry)
/// stays.
fn follow_retired<'a>(gone: &QueuedBranch, rest: impl Iterator<Item = &'a mut QueuedBranch>) {
    if gone.why != RetireWhy::Merged {
        return;
    }
    for other in rest {
        if other.onto == gone.branch {
            other.onto = gone.onto.clone();
            if other.why == RetireWhy::Merged
                && matches!(
                    other.kept_kind(),
                    Some(KeptKind::Base | KeptKind::TargetGone)
                )
            {
                other.kept = None;
            }
        }
    }
}

/// Saves what a cleanup pass changed. A failure is logged, not raised: the
/// queue it would update was saved before the pass, so the next pull repeats
/// the pass.
fn save_cleanup(state: &OriginState, state_dir: &Path) {
    if let Err(e) = state.save(state_dir) {
        tracing::debug!("recording the branch cleanup failed; the next pull repeats it: {e}");
    }
}

/// Adopts the rebase the forge performs on a chain when a layer below it
/// merges, so a surviving layer is not reported as amended for work nobody
/// did.
///
/// Merging one layer of a stack moves every layer above it: GitHub rebases
/// each survivor onto the new trunk, which gives it a new head sha carrying
/// the same content. Left alone, that reads exactly like a reviewer's
/// amendment ([`status`]'s `amended_upstream`), and a share would refuse with
/// [`ProposeOutcome::ProposalDiverged`] over a move this domain asked for.
///
/// Telling the two apart is one comparison per moved layer: a rebase changes
/// what the layer's commit stands on and nothing the layer itself proposes, so
/// a compare from the recorded head to the live one that touches NONE of the
/// layer's own files is a rebase, and the record simply takes the new head.
/// The spec's blob-by-blob check is the same statement over the verbs this
/// provider actually has. Anything else leaves the record exactly as it
/// stands: a compare that touches an own path is a real amendment and must
/// stay visible, a truncated compare is no answer at all (the next poll asks
/// again), and a gone branch ref is the settling paths' business rather than
/// this one's.
///
/// Only ever called after a merge was consumed, and best effort throughout: a
/// failure here leaves the layer looking amended, which is the safe reading
/// and one the user can act on, so it never fails the pull that healed
/// everything else.
async fn adopt_rebased_layers(provider: &dyn Provider, spec: &OriginSpec, state: &mut OriginState) {
    let sub = spec.subpath.as_deref();
    // What each layer stands on, walked bottom to top: the freshly advanced
    // trunk for the bottom layer, the layer below for every other. Recording
    // it keeps the chain's recorded shape intact, which is what
    // `stack_shape_broken` reads to decide a repair is owed.
    let mut parent_head = state.base_commit.clone();
    for index in 0..state.proposals.len() {
        if state.proposals[index].status != ProposalStatus::Open {
            continue;
        }
        let layer = state.proposals[index].clone();
        match rebased_head(provider, spec, &layer, sub).await {
            Some(live) => {
                let record = &mut state.proposals[index];
                record.head_commit = Some(live.clone());
                record.base_commit = Some(parent_head);
                parent_head = live;
            }
            None => {
                // A layer left alone keeps its recorded head, so the layer
                // above it records a base that is stale upstream. That is the
                // consistent reading rather than a guess: the chain stays
                // self-consistent (`stack_shape_broken` sees each base still
                // matching the head below it, so no repair is ordered) and the
                // divergence surfaces where it belongs, as `amended_upstream`
                // on the layer that really moved.
                if let Some(head) = layer.head_commit {
                    parent_head = head;
                }
            }
        }
    }
}

/// The live head of `layer`'s branch when a rebase is the only thing that
/// moved it, `None` in every other case (see [`adopt_rebased_layers`] for what
/// those cases are and why each one is left alone).
async fn rebased_head(
    provider: &dyn Provider,
    spec: &OriginSpec,
    layer: &Proposal,
    sub: Option<&str>,
) -> Option<String> {
    let recorded = layer.head_commit.as_deref()?;
    let live = match provider.branch_ref(spec, &layer.branch).await {
        Ok(Some(live)) => live,
        Ok(None) => return None,
        Err(e) => {
            tracing::debug!(
                "reading proposal #{}'s branch failed; leaving its recorded head alone: {e}",
                layer.number
            );
            return None;
        }
    };
    // A head this machine put there - settled or half-pushed - is nothing to
    // adopt: the share paths own both.
    if head_is_ours(layer, &live) {
        return None;
    }
    let cmp = match provider.compare(spec, recorded, &live).await {
        Ok(cmp) => cmp,
        Err(e) => {
            tracing::debug!(
                "comparing proposal #{}'s heads failed; leaving its recorded head alone: {e}",
                layer.number
            );
            return None;
        }
    };
    if cmp.truncated {
        return None;
    }
    let own: BTreeSet<String> = layer
        .files
        .iter()
        .map(|file| to_repo_relative(&file.path, sub))
        .collect();
    let touches_own = cmp.files.iter().any(|change| {
        own.contains(&change.path)
            || matches!(&change.kind, ChangeKind::Renamed { previous } if own.contains(previous))
    });
    if touches_own { None } else { Some(live) }
}

/// Reports where a domain stands relative to its origin.
///
/// Works fully offline when `probe` is `None`, reporting from origin state and
/// local change detection alone. With a provider, one conditional branch probe
/// fills `behind` and refreshes the stored etag and last-checked time, saved
/// only when the probe reports the branch has moved.
///
/// With a provider and at least one open proposal, exactly one
/// [`Provider::list_open_proposals`] call brings the proposal picture up to
/// date: a record still on the list whose live head differs from the recorded
/// `head_commit` is reported in `amended_upstream`, and a record that left the
/// list is classified by a single state GET and flipped to Merged or Declined
/// in saved state. A flipped record is not consumed - it stays in
/// `state.proposals` and simply leaves this report's open list; moving it to
/// history stays [`pull`]'s job. The list call is best-effort: a failure logs
/// and degrades to the offline picture (local statuses unchanged, no amended
/// flags), never failing the status.
///
/// The four stack fields are read off local state, with one exception: an
/// owed stack link may be settled before they are read (`retry_stack_link`),
/// so a status that could pay the debt reports the healed truth rather than the
/// debt. That needs a provider and `settle_owed_link`, and it costs nothing
/// when nothing is owed - the flag is tested before the capability is.
///
/// `settle_owed_link` is the permission for that one settlement, and nothing
/// else in the report depends on it: `false` reports the debt exactly as it
/// stands, probes nothing and touches no cache, leaving whoever says yes next
/// to pay it off. `github.stacks` is carried through it, and so is one thing
/// this crate deliberately cannot see for itself - whether `probe` is a
/// credential a forge WRITE may go out on. Where it is not (a read verb
/// probing with an instance credential while shares run on somebody's personal
/// one), the layer above passes `false` and the debt waits for a write.
///
/// `reflection` is the domain's Reflection mode in effect, the one share
/// changes detect with, so the count here agrees with the change list while
/// a switch is pending.
pub async fn status(
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    probe: Option<&dyn Provider>,
    settle_owed_link: bool,
    reflection: crystalline_core::ReflectionMode,
) -> Result<OriginStatusReport, RemoteError> {
    status_with_changes(
        spec,
        domain_root,
        state_dir,
        probe,
        settle_owed_link,
        reflection,
    )
    .await
    .map(|(report, _, _)| report)
}

/// [`status`], with the local changes its count was taken from, so a caller
/// that also lists them reads the working tree once rather than twice, and
/// with the moment right before that walk: after the probe, however long it
/// took.
pub async fn status_with_changes(
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    probe: Option<&dyn Provider>,
    settle_owed_link: bool,
    reflection: crystalline_core::ReflectionMode,
) -> Result<(OriginStatusReport, LocalChanges, Instant), RemoteError> {
    let mut state = load_origin_state(state_dir)?;

    let mut behind = None;
    if let Some(provider) = probe {
        match provider
            .branch_head(spec, state.ref_etag.as_deref())
            .await?
        {
            HeadProbe::Unchanged => behind = Some(false),
            HeadProbe::Changed { head, etag } => {
                let is_behind = head != state.base_commit;
                behind = Some(is_behind);
                // Refresh the stored etag only while the branch still sits at
                // the base commit: `ref_etag` is the conditional marker for the
                // integrated head, and storing a moved head's etag here would
                // make a later `pull` see Unchanged and wrongly skip
                // integrating it. When behind, the marker is left as it is.
                if !is_behind {
                    state.ref_etag = etag;
                }
                state.last_checked = Some(time::now());
                state.save(state_dir)?;
            }
        }
    }

    // A link this machine owes the forge is settled before anything is
    // reported, so a status names the chain as it really stands rather than as
    // the last failed call left it. The debt is tested first: an origin that
    // owes nothing never asks whether the forge serves stacks at all. A caller
    // that withheld its permission settles nothing and simply reports the debt.
    //
    // Nothing on this path may fail the status, the capability check included:
    // its one error is the save that caches a fresh verdict, and a status that
    // could not write that cache still has every answer it came for.
    if let Some(provider) = probe
        && state.stack_link_pending
    {
        match stacks_available(provider, spec, &mut state, state_dir, settle_owed_link).await {
            Ok(true) => retry_stack_link(provider, spec, &mut state, state_dir).await,
            Ok(false) => {}
            Err(e) => {
                tracing::debug!("the stacks probe failed; reporting the owed link as it is: {e}");
            }
        }
    }

    // One live list call, made only when there is an open record for it to
    // say something about, tells two things at once: which open proposals a
    // reviewer amended out from under us, and which ones left the open list
    // upstream (merged or declined elsewhere). A failure degrades to today's
    // offline behavior rather than failing the status.
    let mut amended_upstream = Vec::new();
    if let Some(provider) = probe
        && state
            .proposals
            .iter()
            .any(|p| p.status == ProposalStatus::Open)
    {
        match provider.list_open_proposals(spec).await {
            Ok(open_list) => {
                let mut dirty = false;
                for prop in state.proposals.iter_mut() {
                    if prop.status != ProposalStatus::Open {
                        continue;
                    }
                    match open_list.iter().find(|o| o.number == prop.number) {
                        Some(live) => {
                            // `head_is_ours` rather than a bare comparison, so
                            // this machine's own interrupted update is not
                            // reported to the user as a reviewer's amendment.
                            if !head_is_ours(prop, &live.head_sha) {
                                amended_upstream.push(prop.number);
                            }
                        }
                        None => {
                            // Gone from the open list: one GET classifies it.
                            // The flip is applied and saved, but NOT consumed -
                            // consumption stays a pull concern; status only
                            // makes the user see the truth.
                            match provider.proposal_state(spec, prop.number).await {
                                Ok(refreshed) => {
                                    let new_status = match refreshed {
                                        ProposalState::Merged => ProposalStatus::Merged,
                                        ProposalState::Declined => ProposalStatus::Declined,
                                        ProposalState::Open => continue,
                                    };
                                    prop.status = new_status;
                                    dirty = true;
                                }
                                Err(e) => {
                                    // Same degradation as a failed list: the
                                    // record keeps its local status rather
                                    // than failing the status.
                                    tracing::debug!(
                                        "classifying proposal #{} failed; keeping its local status: {e}",
                                        prop.number
                                    );
                                }
                            }
                        }
                    }
                }
                if dirty {
                    state.save(state_dir)?;
                }
            }
            Err(e) => {
                // Degrade to today's offline behavior: local statuses
                // unchanged, no amended flags.
                tracing::debug!("open-proposal list failed; reporting local state: {e}");
            }
        }
    }

    // After the probe, not before: a layer the forge just reported declined
    // hands its files back to this count.
    let began = Instant::now();
    let local = local_changes_off_runtime(
        domain_root,
        unshared_base(&state),
        state_dir,
        reflection,
        Digests::Remembered,
    )
    .await?;

    let report = report_of(&state, behind, amended_upstream, Some(&local));
    Ok((report, local, began))
}

/// What the saved origin state alone says of a domain: no walk of the folder,
/// no provider and no write. It reads one file, but that file lists every file
/// of the domain, so a caller on a runtime thread hands it to the blocking
/// pool. `behind` is `None` and `amended_upstream` empty, as in every offline
/// status.
///
/// `local_changes` and `skipped_large` are not counted here: they are always 0
/// and empty and say nothing about the folder. [`status`] counts them.
///
/// A domain with no saved state is [`RemoteError::Refused`]; a state that is
/// there and cannot be read is any other error.
pub fn status_of_state(state_dir: &Path) -> Result<OriginStatusReport, RemoteError> {
    let state = load_origin_state(state_dir)?;
    Ok(report_of(&state, None, Vec::new(), None))
}

/// The saved state of a domain that must have one.
fn load_origin_state(state_dir: &Path) -> Result<OriginState, RemoteError> {
    OriginState::load(state_dir)?.ok_or_else(|| {
        RemoteError::Refused(
            "this domain has no origin state; add the domain from its origin first".to_string(),
        )
    })
}

/// The report over `state`, with the two walk fields from `local`; without a
/// walk they are empty.
fn report_of(
    state: &OriginState,
    behind: Option<bool>,
    amended_upstream: Vec<u64>,
    local: Option<&LocalChanges>,
) -> OriginStatusReport {
    let open_proposals = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .cloned()
        .collect();
    let declined_proposals = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Declined)
        .cloned()
        .collect();
    // Every Merged record still standing in `state.proposals` is one this
    // domain has not pulled in: a consumed one has already moved to history.
    let merged_unconsumed = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Merged)
        .map(|p| p.number)
        .collect();

    OriginStatusReport {
        repo: state.repo.clone(),
        branch: state.branch.clone(),
        base_commit: state.base_commit.clone(),
        behind,
        local_changes: local.map_or(0, LocalChanges::substantive_count),
        skipped_large: local.map_or_else(Vec::new, |local| local.skipped_large.clone()),
        open_proposals,
        declined_proposals,
        merged_unconsumed,
        conflicts: state.conflicts.clone(),
        last_checked: state.last_checked,
        amended_upstream,
        stack_number: state.stack_number,
        stack_wedged: under_an_open_layer(state)
            .iter()
            .filter(|p| p.status == ProposalStatus::Declined)
            .map(|p| p.number)
            .collect(),
        repair_pending: state.repair_pending,
        stack_link_pending: state.stack_link_pending,
        direct_shares: state.direct_shares.clone(),
        direct_refused: state.direct_refused.clone(),
        kept_branches: state
            .retire_queue
            .iter()
            .filter(|b| b.kept.is_some())
            .cloned()
            .collect(),
    }
}

/// The recorded layers that still carry an OPEN layer above them, in chain
/// order.
///
/// One walk answers both questions this crate asks about a closed layer left
/// inside a chain, because they are the same question: is there still open
/// work standing on it? A Declined one there is a wedge a repair has to close
/// ([`OriginStatusReport::stack_wedged`]); a Merged one there is content a
/// replay would rebuild without ([`merged_layer_blocking_repair`]). Above the
/// topmost open layer neither is true: nothing is stacked on it, so nothing is
/// replayed over it.
fn under_an_open_layer(state: &OriginState) -> &[Proposal] {
    match state
        .proposals
        .iter()
        .rposition(|p| p.status == ProposalStatus::Open)
    {
        Some(top) => &state.proposals[..top],
        None => &[],
    }
}

/// Everything a share call carries besides the domain itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct ShareOptions<'a> {
    /// The proposal's title (a new layer) or commit message (an amend).
    pub title: Option<&'a str>,
    /// The proposal's description body.
    pub description: Option<&'a str>,
    /// A line the caller adds at the end of the pull request body or the
    /// commit message, after the description or the generated body. The
    /// engine says with it why a file it added itself rides along (the team
    /// marker in the MANIFEST); this crate only places it.
    pub note: Option<&'a str>,
    /// Amend this open layer instead of stacking a new proposal.
    pub proposal: Option<u64>,
    /// Whether stacked proposals may be used at all (github.stacks config).
    pub stacks_allowed: bool,
    /// The GitHub login this share acts as, recorded on the proposal record it
    /// creates (see [`Proposal::author_login`]). An update or an amend leaves a
    /// recorded author alone.
    ///
    /// Opaque here: the caller resolves who is sharing and hands the answer
    /// down as a string, so nothing in this crate learns what an identity is.
    /// `None` is "no login to name" rather than "nobody", so an update never
    /// erases a recorded author with it.
    pub author_login: Option<&'a str>,
    /// The domain-relative paths this share carries, or `None` for the whole
    /// unshared delta.
    ///
    /// Opaque here in the same sense `author_login` is: the caller decides
    /// which files a person or an agent picked, and this crate only filters
    /// the delta it detected down to them (see `select_share_files`). An
    /// empty slice is a selection of nothing, which is
    /// [`ProposeOutcome::NothingToShare`] rather than an error.
    pub files: Option<&'a [String]>,
    /// How this share reaches the team: a proposal for review, or a commit
    /// straight onto the connected branch. The caller reads it off the
    /// domain's MANIFEST at share time (`crystalline_core::sharing_at`); this
    /// crate never opens the MANIFEST for it.
    pub sharing: Sharing,
    /// The Reflection mode in effect, which the caller reads (the engine knows
    /// whether a switch is pending); this crate never decides it. `Off` while
    /// a switch is pending, so the engrams still under `reflections/` keep
    /// being shared.
    pub reflection: crystalline_core::ReflectionMode,
    /// How a share on a `sharing: direct` domain goes: `Some(true)` opens a
    /// proposal with the stacking and amend rules of a proposal domain,
    /// `Some(false)` tries the direct commit only and never falls back, and
    /// `None` lets `share_route` decide from the refusal recorded for
    /// `author_login`. A domain that opens proposals ignores it.
    pub as_proposal: Option<bool>,
}

/// The changes a share carries once the caller's selection is applied: the
/// whole delta for `None`, and exactly the chosen paths (plus the generated
/// listings of the folders they live in) for `Some`.
///
/// Filtering happens here rather than inside detection, and after it rather
/// than before, for one reason: what a path is measured against is the delta
/// this share would carry, so a path that is not among it can be refused by
/// name instead of quietly sharing nothing. Every unknown path is named at
/// once, since a caller fixing a typo would rather see all of them than one
/// per attempt.
///
/// **A folder's generated listing rides along with the folder's own files.**
/// An `index.md` is derived from the engrams beside it, so a selection that
/// shares an engram and leaves its folder's listing behind would publish a
/// listing that disagrees with the folder it describes. The rule is the
/// narrow one: the listing of the folder a selected path lives in, never the
/// listings above it, which describe folders this share is not changing the
/// contents of. A listing named explicitly is a selected path like any other.
///
/// A selection that matches nothing leaves an empty change list, which every
/// caller already reads as [`ProposeOutcome::NothingToShare`].
fn select_share_files(
    local: crate::changes::LocalChanges,
    files: Option<&[String]>,
) -> Result<crate::changes::LocalChanges, RemoteError> {
    let Some(files) = files else {
        return Ok(local);
    };
    // A change whose spelling on disk differs only in case is reported at the
    // base's spelling, so `ls` and the preview can disagree about one path's
    // case. Both spellings select it, and both resolve to the reported one.
    let mut detected: BTreeMap<&str, &str> =
        local.changes.iter().map(|c| (c.path(), c.path())).collect();
    for (reported, on_disk) in &local.disk_paths {
        if detected.contains_key(reported.as_str()) {
            detected.insert(on_disk.as_str(), reported.as_str());
        }
    }
    let mut chosen: BTreeSet<String> = BTreeSet::new();
    let mut unknown: Vec<String> = Vec::new();
    for raw in files {
        let path = normalize_selected_path(raw);
        if let Some(reported) = detected.get(path.as_str()) {
            chosen.insert((*reported).to_string());
        } else if !unknown.contains(&path) {
            unknown.push(path);
        }
    }
    if !unknown.is_empty() {
        return Err(RemoteError::Refused(format!(
            "not among this domain's unshared changes: {}; take the paths from the share preview, which lists every file a share would carry, or leave the file list out to share everything",
            unknown.join(", ")
        )));
    }
    let folders: BTreeSet<&str> = chosen
        .iter()
        .filter(|path| !crystalline_core::is_index_path(path))
        .map(|path| folder_of(path))
        .collect();
    let changes = local
        .changes
        .into_iter()
        .filter(|change| {
            let path = change.path();
            chosen.contains(path)
                || (crystalline_core::is_index_path(path) && folders.contains(folder_of(path)))
        })
        .collect();
    Ok(crate::changes::LocalChanges {
        changes,
        skipped_large: local.skipped_large,
        disk_paths: local.disk_paths,
    })
}

/// The folder a domain-relative path lives in, `""` for the domain root.
fn folder_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(at) => &path[..at],
        None => "",
    }
}

/// A selected path in the shape detection reports paths in.
///
/// Only the shapes a person or a shell plausibly types: surrounding
/// whitespace, a `./` prefix and Windows separators. Anything else is left
/// alone and simply fails to match, which is a refusal naming the path rather
/// than a guess about what was meant.
///
/// Public so a caller that checks a selection before the share (the engine's
/// draft conflict gate) reads a name exactly as the share will.
pub fn normalize_selected_path(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    trimmed
        .strip_prefix("./")
        .unwrap_or(trimmed.as_str())
        .to_string()
}

/// The detected change `raw` names, or `None` when it names nothing among
/// them.
///
/// Both spellings select a change: the reported one (the base snapshot's, the
/// name every stamp and proposal record carries) and the one on disk, which
/// differ for a case-only rename. The answer is always the reported change,
/// so a caller reads and writes through [`LocalChanges::disk_path`] exactly
/// as a share does. A generated listing is never resolved, whatever the
/// domain's MANIFEST says about sharing listings: no list of local changes
/// names one, so no path a caller took from such a list can be one, and a
/// caller that typed one by hand is answered as for any other unknown path.
pub fn resolve_local_change<'a>(local: &'a LocalChanges, raw: &str) -> Option<&'a LocalChange> {
    let wanted = normalize_selected_path(raw);
    if crystalline_core::is_index_path(&wanted) {
        return None;
    }
    local
        .substantive()
        .find(|change| change.path() == wanted || local.disk_path(change.path()) == wanted)
}

/// Both byte sides of one detected change.
///
/// The base side is what the path's stamp describes ([`unshared_sources`]):
/// the base snapshot's copy for a path whose stamp is the trunk's, which is
/// the team's version for a modification and the last known content for a
/// deletion, and the local copy of the shared content for a path an open or
/// merged proposal carries. `None` for an addition, and `None` for a
/// proposal's path with no local copy (a proposal shared by a version before
/// 0.37.0): this never fetches. The
/// current side is the working-tree file, read at the on-disk spelling
/// through the validated join; `None` for a deletion, whose current side is
/// absence and is not read from disk at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSides {
    /// The change as detection reported it.
    pub change: LocalChange,
    /// The base copy, or `None`.
    pub base: Option<Vec<u8>>,
    /// The working-tree bytes, or `None`.
    pub current: Option<Vec<u8>>,
}

/// [`ChangeSides`] for the change `raw` names, or `None` when it names none
/// (see [`resolve_local_change`]). Reads two files at most and nothing else.
///
/// `sources` is the map `local` was detected against, with the source of
/// every stamp ([`unshared_sources`]).
pub fn local_change_sides(
    domain_root: &Path,
    state_dir: &Path,
    sources: &TipSources,
    local: &LocalChanges,
    raw: &str,
) -> Result<Option<ChangeSides>, RemoteError> {
    let Some(change) = resolve_local_change(local, raw) else {
        return Ok(None);
    };
    let path = change.path();
    let base = match change {
        LocalChange::Added { .. } => None,
        LocalChange::Modified { .. } | LocalChange::Deleted { .. } => {
            match sources.get(path).map(|(_, source)| source) {
                Some(TipSource::Record { sha256, .. }) => {
                    state::read_proposed_copy(state_dir, sha256)?
                }
                Some(TipSource::Trunk) | None => state::read_base_file(state_dir, path)?,
            }
        }
    };
    let current = match change {
        LocalChange::Deleted { .. } => None,
        LocalChange::Added { .. } | LocalChange::Modified { .. } => {
            let wt_path = checked_working_path(state_dir, domain_root, local.disk_path(path))?;
            read_optional_file(&wt_path)?
        }
    };
    Ok(Some(ChangeSides {
        change: change.clone(),
        base,
        current,
    }))
}

/// The cached stacks verdict for this origin, probing once when unknown.
///
/// A forge either serves stacks or it does not, and that answer does not
/// change between two shares, so it is asked once per origin and kept in
/// origin state. `stacks_allowed = false` (the `github.stacks` config) is the
/// user saying no before the question is worth asking: it short-circuits
/// without probing and without consulting or touching the cache, so turning
/// the setting back on finds the cache exactly as it was.
///
/// Only two answers are verdicts worth remembering: the forge served the
/// listing, or it said it does not serve stacks at all. Any other failure -
/// offline, a 500, a timeout - is this probe failing rather than the forge
/// answering, so the share falls back for this run alone and nothing is
/// cached: the next share asks again. An optional capability is never worth
/// failing a share over.
async fn stacks_available(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
    state_dir: &Path,
    stacks_allowed: bool,
) -> Result<bool, RemoteError> {
    if !stacks_allowed {
        return Ok(false);
    }
    if let Some(cached) = state.stacks_available {
        return Ok(cached);
    }
    let verdict = match provider.list_stacks(spec, None).await {
        Ok(_) => true,
        Err(RemoteError::StacksUnsupported) => false,
        Err(e) => {
            tracing::debug!("the stacks probe failed; sharing without stacking this time: {e}");
            return Ok(false);
        }
    };
    state.stacks_available = Some(verdict);
    state.save(state_dir)?;
    Ok(verdict)
}

/// Whether this origin's open chain is one more layers may be stacked onto.
///
/// Zero or one open proposal is trivially compatible: there is no chain to be
/// inconsistent with. Beyond that the chain must be one this machine knows as
/// a stack - a recorded stack number, or a link it still owes the forge. A
/// multi-open state carrying neither predates stacking, and its shares take
/// the fallback flows.
fn chain_is_stacked(state: &OriginState) -> bool {
    let open = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .count();
    open <= 1 || state.stack_number.is_some() || state.stack_link_pending
}

/// The chain tip: what the working tree would look like if every open layer
/// were already merged, as a base snapshot manifest
/// [`crate::changes::detect_local_changes`] can compare against.
///
/// This is the base a stacked share detects against, and it is a base rather
/// than a filter on purpose. A layer must record ITS delta and nothing else:
/// with the trunk as the base, every layer re-proposes what the layers below
/// it already carry, a share with nothing new opens an empty layer instead of
/// reporting nothing to share, and a delete of a file only a lower layer
/// holds is invisible, because the trunk never carried that file at all.
///
/// The overlay is the trunk snapshot with each OPEN layer's own recorded
/// files laid over it in `state.proposals` order (bottom to top, which is the
/// order the layers stack in): an added or modified path takes that layer's
/// recorded digest and size, a deleted path leaves the map. Tasks 7, 8 and 9
/// reuse this - an amend recomputes one layer's delta against the tip below
/// it, a withdrawal excises a layer from the chain, and a pull adopts what a
/// merged layer brought in.
fn effective_tip_files(state: &OriginState) -> BTreeMap<String, BaseStamp> {
    let open: Vec<&Proposal> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .collect();
    tip_files_over(&state.files, &open)
}

/// [`effective_tip_files`] over an explicit layer list, for a caller that
/// knows some recorded layer is about to leave the chain (a preview mirroring
/// the settle a share would perform on a gone branch ref).
///
/// A layer entry with no recorded digest is skipped rather than guessed at:
/// the path keeps its trunk stamp, so the file reads as this share's own work
/// again. That costs a redundant tree write and never loses a change. Only a
/// record written before those fields existed can be in that shape, and such
/// a record cannot sit on a stacked chain, since stacking and the fields
/// shipped together. A recorded size is used when present and falls back to
/// the trunk's, which can at worst produce that same redundant write.
fn tip_files_over(
    base: &BTreeMap<String, BaseStamp>,
    layers: &[&Proposal],
) -> BTreeMap<String, BaseStamp> {
    tip_stamps(&tip_sources_over(base, layers))
}

/// Where the content of one path of a chain tip comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TipSource {
    /// The trunk: the base snapshot holds the bytes.
    Trunk,
    /// A proposal record laid over the trunk: its local copy under the state
    /// folder holds the bytes, or the blob it names on GitHub.
    Record {
        /// The proposal number.
        number: u64,
        /// The digest of the shared bytes, which is also the stamp's digest.
        sha256: String,
        /// The git blob sha of the shared bytes, `None` on a record from
        /// before 0.17.0.
        blob_sha: Option<String>,
        /// Whether the record has a push in flight
        /// ([`Proposal::pending_head_commit`]): a share into it moved, or
        /// tried to move, its branch and never recorded the result. The
        /// branch may then carry content this record does not name, so a
        /// discard refuses the path ([`DiscardRefusal::SharePending`]) until
        /// a share into the proposal finishes.
        pending: bool,
    },
}

/// A chain tip with the source of every stamp: what `tip_sources_over`
/// builds, so the base a detection runs against and the content a discard
/// restores always come from one walk and can never disagree.
pub type TipSources = BTreeMap<String, (BaseStamp, TipSource)>;

/// The stamps of `sources`, the base map a detection runs against.
pub fn tip_stamps(sources: &TipSources) -> BTreeMap<String, BaseStamp> {
    sources
        .iter()
        .map(|(path, (stamp, _))| (path.clone(), stamp.clone()))
        .collect()
}

/// [`tip_files_over`], remembering which record set each stamp. The rules
/// are the same: bottom to top, an added or modified entry with no digest
/// is skipped (the path keeps what stood below), a deleted one removes the
/// path.
fn tip_sources_over(base: &BTreeMap<String, BaseStamp>, layers: &[&Proposal]) -> TipSources {
    let mut tip: TipSources = base
        .iter()
        .map(|(path, stamp)| (path.clone(), (stamp.clone(), TipSource::Trunk)))
        .collect();
    for layer in layers {
        for file in &layer.files {
            match file.change {
                ProposedChange::Added | ProposedChange::Modified => {
                    let Some(sha256) = file.sha256.clone() else {
                        continue;
                    };
                    let size = file
                        .size
                        .or_else(|| base.get(&file.path).map(|stamp| stamp.size))
                        .unwrap_or_default();
                    let source = TipSource::Record {
                        number: layer.number,
                        sha256: sha256.clone(),
                        blob_sha: file.blob_sha.clone(),
                        pending: layer.pending_head_commit.is_some(),
                    };
                    tip.insert(file.path.clone(), (BaseStamp { sha256, size }, source));
                }
                ProposedChange::Deleted => {
                    tip.remove(&file.path);
                }
            }
        }
    }
    tip
}

/// The records [`unshared_base`] lays over the trunk, bottom first: every
/// Open or Merged record on the stacked path, none off it.
fn unshared_layer_refs(state: &OriginState) -> Vec<&Proposal> {
    if state.stacks_available != Some(true) || !chain_is_stacked(state) {
        return Vec::new();
    }
    state
        .proposals
        .iter()
        .filter(|p| matches!(p.status, ProposalStatus::Open | ProposalStatus::Merged))
        .collect()
}

/// The records [`unshared_base`] lays over the trunk, bottom first: every
/// Open or Merged record on the stacked path, and none off it.
pub fn unshared_layers(state: &OriginState) -> Vec<Proposal> {
    unshared_layer_refs(state).into_iter().cloned().collect()
}

/// [`unshared_base`] with the source of every stamp: the map a discard and
/// the change sides read, so a path whose stamp comes from a proposal record
/// is restored and shown from that record's content, not the trunk's.
pub fn unshared_sources(state: &OriginState) -> TipSources {
    tip_sources_over(&state.files, &unshared_layer_refs(state))
}

/// The base an unshared-work walk counts against.
///
/// On the stacked path a share detects against the chain tip, so a status
/// must too, or the badge, the CLI status line and both share nudges say
/// "unshared" about work an open proposal already carries while the share
/// plan says there is nothing to share. The path is known from the cached
/// probe verdict alone: a status may run offline and never probes, and an
/// origin that has not shared on the stacked path has no stacked chain to
/// count against. Every Open or Merged record is in the tip - an open layer's
/// files are proposed, a merged record still standing here is one the next
/// sync consumes and its files are upstream already - and a Declined record
/// is not, so its files read as work again. Off the stacked path the amend
/// flow re-proposes everything against the trunk, and the trunk count is
/// right there.
///
/// Public because a status is not the only walk: every unshared-work walk in
/// the service crate reads this base too - the change detail behind the CLI's
/// ahead line and its `--files` list, and the `unshared_work` the session
/// hook's share nudge, the write-receipt trailer and the owned-changes count
/// are all computed from - so no surface can disagree with the badge beside
/// it.
///
/// It is the stamps of [`unshared_sources`]; a discard reads that map
/// instead, so it puts a path back to what its stamp describes.
pub fn unshared_base(state: &OriginState) -> BTreeMap<String, BaseStamp> {
    let layers = unshared_layer_refs(state);
    if layers.is_empty() {
        return state.files.clone();
    }
    tip_files_over(&state.files, &layers)
}

/// Whether a stack write failed because the stack this machine records is no
/// longer the open chain, rather than because the write itself went wrong.
///
/// Two answers say it, and neither is retryable - the identical call would
/// fail identically forever, which is exactly the wedge this exists to end:
///
/// - the forge's base-ref 422 ("pull requests must form a stack..."), which
///   an `extend_stack` earns whenever the recorded stack's TOP member is not
///   the layer the new one was branched from. A member closed out from under
///   the chain is the everyday reason, since closing a member neither removes
///   it from the stack nor retargets anything;
/// - a 404 on a path naming a concrete stack number, which is that stack
///   being gone outright - dissolved on the website by somebody who did not
///   tell this machine. (The GitHub client keeps that distinct from
///   [`RemoteError::StacksUnsupported`] precisely so this can read it.)
///
/// [`rebuild_stack`] is what settles both.
fn stack_no_longer_matches(e: &RemoteError) -> bool {
    match e {
        RemoteError::Api { status: 404, .. } => true,
        RemoteError::Api {
            status: 422,
            message,
            ..
        } => message.to_lowercase().contains("form a stack"),
        _ => false,
    }
}

/// Dissolves the stack this machine records and creates a fresh one over the
/// whole open chain: the one move that settles a stack the forge no longer
/// matches, and the only thing that unwedges an `extend_stack` the forge
/// refuses on the chain rule.
///
/// Bounded on purpose: one dissolve, one create, no loop and no second
/// attempt. A dissolve of a stack that is already gone is a 404 and means the
/// work is done; a create that fails leaves the caller to record the debt as
/// [`crate::state::OriginState::stack_link_pending`], and the next operation
/// comes back through here rather than around again.
async fn rebuild_stack(
    provider: &dyn Provider,
    spec: &OriginSpec,
    stack: u64,
    open: &[u64],
) -> Result<u64, RemoteError> {
    match provider.dissolve_stack(spec, stack).await {
        Ok(()) => {}
        Err(RemoteError::Api { status: 404, .. }) => {
            tracing::debug!("stack {stack} was already gone");
        }
        Err(RemoteError::StacksUnsupported) => {
            tracing::debug!("this forge no longer serves stacks; nothing to dissolve");
        }
        Err(e) => return Err(e),
    }
    provider
        .create_stack(spec, open)
        .await
        .map(|info| info.number)
}

/// Settles a stack link this machine still owes the forge, best effort.
///
/// A layer whose `create_stack` or `extend_stack` call failed leaves the
/// chain degraded rather than wrong: every pull request exists, they are
/// simply not grouped. [`crate::state::OriginState::stack_link_pending`]
/// records that debt, and this pays it off at the start of the next share,
/// withdrawal or status, before that operation does any work of its own.
///
/// Which call settles it follows from what is already known: with no stack
/// number the whole open chain is grouped in one `create_stack`; with one,
/// the forge is asked which members it holds and only the missing layers are
/// added. Fewer than two open layers is not a chain at all, so the flag is
/// simply cleared. Every failure here is swallowed and logged - the debt
/// stays recorded and the next operation tries again.
///
/// With one exception, because retrying is exactly what must not happen
/// there: an extend the forge refuses because the recorded stack is no longer
/// the open chain ([`stack_no_longer_matches`]) would be retried forever and
/// heal nothing, so it is rebuilt instead ([`rebuild_stack`]) - once, in this
/// call, over the whole open chain.
async fn retry_stack_link(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
    state_dir: &Path,
) {
    if !state.stack_link_pending {
        return;
    }
    let open: Vec<u64> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .map(|p| p.number)
        .collect();
    if open.len() < 2 {
        state.stack_link_pending = false;
        if let Err(e) = state.save(state_dir) {
            tracing::debug!("clearing the stale stack-link debt failed: {e}");
        }
        return;
    }

    let linked = match state.stack_number {
        None => provider
            .create_stack(spec, &open)
            .await
            .map(|info| Some(info.number)),
        Some(number) => match provider.list_stacks(spec, Some(open[0])).await {
            Ok(stacks) => {
                let known: Vec<u64> = stacks
                    .iter()
                    .find(|s| s.number == number)
                    .map(|s| s.members.iter().map(|m| m.number).collect())
                    .unwrap_or_default();
                let missing: Vec<u64> = open
                    .iter()
                    .copied()
                    .filter(|n| !known.contains(n))
                    .collect();
                if missing.is_empty() {
                    Ok(Some(number))
                } else {
                    match provider.extend_stack(spec, number, &missing).await {
                        Ok(_) => Ok(Some(number)),
                        // The recorded stack is not the open chain any more,
                        // so no number of retries adds anything to it.
                        Err(e) if stack_no_longer_matches(&e) => {
                            rebuild_stack(provider, spec, number, &open).await.map(Some)
                        }
                        Err(e) => Err(e),
                    }
                }
            }
            Err(e) => Err(e),
        },
    };

    match linked {
        Ok(number) => {
            state.stack_number = number;
            state.stack_link_pending = false;
            if let Err(e) = state.save(state_dir) {
                tracing::debug!("recording the settled stack link failed: {e}");
            }
        }
        Err(e) => {
            tracing::debug!("the owed stack link still fails; the chain stays degraded: {e}");
        }
    }
}

/// How one share reaches the team, decided before anything is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShareRoute {
    /// A commit onto the connected branch. `fall_back` opens a proposal with
    /// the same commit when the branch refuses it.
    Direct {
        /// Whether a refusal opens a proposal.
        fall_back: bool,
    },
    /// The proposal path: open, stack, update or amend.
    Proposal,
}

/// The route of a share with `options` against `state`.
///
/// A proposal domain always proposes. On a direct domain `as_proposal`
/// decides when it is given. Without it, the share goes as a proposal when
/// the acting login has an open proposal of its own (see
/// [`own_open_proposal`]) and either a refusal is recorded for that login (so
/// work is not split between the branch and a proposal) or the share names a
/// proposal to amend; otherwise it tries the direct commit.
///
/// Only the acting login's refusal and proposals count
/// ([`ShareOptions::author_login`]): on an instance where several people
/// share, one person's refused share never steers another person's. The
/// direct attempt falls back while that login's refusal is recorded, and only
/// while no proposal of anyone's is open here: a fallback opens a fresh bottom
/// layer, which another person's open chain has no room for, so such a share
/// answers the refusal instead and offers no proposal
/// (`ProposeOutcome::BranchProtected::offers_proposal` is false): a proposal
/// share there answers `ProposalOpen` (see [`foreign_proposal_block`]).
pub(crate) fn share_route(options: &ShareOptions<'_>, state: &OriginState) -> ShareRoute {
    if options.sharing != Sharing::Direct {
        return ShareRoute::Proposal;
    }
    match options.as_proposal {
        Some(true) => ShareRoute::Proposal,
        Some(false) => ShareRoute::Direct { fall_back: false },
        None => {
            let refused = state.direct_refusal_for(options.author_login).is_some();
            let own_open = own_open_proposal(state, options.author_login).is_some();
            if own_open && (refused || options.proposal.is_some()) {
                ShareRoute::Proposal
            } else {
                ShareRoute::Direct {
                    fall_back: refused && open_proposal(state).is_none(),
                }
            }
        }
    }
}

/// Proposes a domain's local changes as a pull request against its origin.
///
/// `domain_name` is the domain's registered name, the contract's sole
/// authority over what a share calls the domain: it seeds the branch slug
/// (see `share_branch_name`) and the generated title and body, regardless
/// of what `domain_root`'s own directory happens to be named.
///
/// The algorithm, in order: pull first, so every proposal is opened
/// mergeable (any upstream movement is integrated onto the working tree
/// before anything is proposed); refuse with [`RemoteError::ConflictsPending`]
/// when any conflict is open afterward, new or pre-existing, before a single
/// provider write call is made; detect local changes against the
/// now-current base, reporting [`ProposeOutcome::NothingToShare`] when there
/// are none; supersede any declined proposal (moved to history keeping
/// `Declined`, its branch queued for `retire_branches`, which deletes it
/// unless an open pull request is based on it or comes from it); then either
/// update the one open proposal in place or create a new one.
///
/// Two shapes of chain live behind that last step. On a forge that serves
/// stacks, with `stacks_allowed` on, a share never rewrites what is already
/// open: it opens a NEW proposal layered on the top open one (its tree built
/// on that layer's head, its commit carrying exactly one parent, its pull
/// request targeting that layer's branch) and links it into the forge's
/// stack, so every share stays reviewable on its own. A layer is detected
/// against the chain TIP rather than the trunk (see `effective_tip_files`),
/// so it records its own delta and nothing the layers below it already carry:
/// a share with nothing new is [`ProposeOutcome::NothingToShare`] even with a
/// chain open, and retiring a file only a lower layer holds is a change like
/// any other. Everything below is the fallback that path falls back to, and
/// the flow a chain this machine does not know as a stack keeps.
///
/// `options.proposal` names a layer to amend instead, the verb a reviewer's
/// feedback is answered with: the share lands on that layer's own branch and
/// `amend_layer` replays every layer above it onto the amended head, so the
/// chain heals itself rather than needing a manual re-base. A number that is
/// not an open layer is refused with the open layers listed. Off the stacked
/// path the number can only name the one living proposal, and amending it is
/// exactly the in-place update this function has always done.
///
/// An amend whose cascade dies half-way is answered by retrying the same
/// amend, so the repair a stacking share runs happens on this path too, and it
/// happens BEFORE the named layer is resolved: the amended content is recorded
/// before the cascade starts, so the retry has nothing new to share, and a
/// target resolved first would carry that answer back over a chain still
/// broken. Healing first also means the layer the number names, and the layers
/// a refusal lists, are read off the records the repair left rather than the
/// ones it was handed. Off the stacked path no repair machinery runs at all.
///
/// On the fallback path a domain has at most one open proposal at a time.
/// When one is open, this
/// pushes a fresh commit onto its branch and rewrites its body rather than
/// opening a second pull request ([`ProposeOutcome::Updated`]), and refuses
/// with [`ProposeOutcome::ProposalDiverged`] - before any provider write -
/// when a reviewer has moved the branch away from every head this machine
/// recorded (see `head_is_ours`: the settled head, a half-finished push this
/// machine announced before making it, or no recorded head at all). An open
/// record whose branch ref is gone is settled from the proposal's own state
/// (an open pull request with no branch counts as declined) and the share
/// falls through to a fresh creation.
///
/// `options.files` narrows what the share carries to a chosen subset of the
/// detected delta (`select_share_files`): the paths named, plus the
/// generated listings of the folders they live in. It applies to every path
/// through this function, a new layer and an amend alike, and what it leaves
/// out simply stays an unshared local change for a later share. A path that
/// is not among the detected changes refuses the whole share by name rather
/// than being dropped, and a selection matching nothing is
/// [`ProposeOutcome::NothingToShare`].
///
/// Creating uploads each added or modified file's content as a blob, builds a
/// tree from the base commit with every domain-relative path re-prefixed to
/// its repo-relative form (see `to_repo_relative`), commits it, opens a
/// share branch named per `share_branch_name` and opens the pull request;
/// finally the proposal is recorded in state (status `Open`) and saved. Local
/// files are never touched: a share only ever reads them.
///
/// Every added or modified file a share proposes is also kept as a local
/// copy under the state folder (see [`state::write_proposed_copy`]), and the
/// share ends by pruning those copies to what the saved records carry, on
/// success and on failure alike.
pub async fn propose(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    options: ShareOptions<'_>,
) -> Result<ProposeOutcome, RemoteError> {
    let result = propose_inner(provider, spec, domain_root, domain_name, state_dir, options).await;
    prune_proposed_copies_after(state_dir);
    result
}

/// The body of [`propose`], before its prune.
async fn propose_inner(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    options: ShareOptions<'_>,
) -> Result<ProposeOutcome, RemoteError> {
    let ShareOptions {
        title,
        description,
        author_login,
        ..
    } = options;
    // The caller's text and the note that ends whichever body the share
    // writes, carried as one value to every place a body is written.
    let description = Description {
        text: description,
        note: options.note,
    };
    // Freshness first: every proposal must be mergeable at creation.
    pull(provider, spec, domain_root, state_dir).await?;
    let mut state = OriginState::load(state_dir)?.ok_or_else(|| {
        RemoteError::Refused(
            "this domain has no origin state; add the domain from its origin first".to_string(),
        )
    })?;
    // A refused direct commit means nothing on a domain that opens proposals,
    // for anyone: cleared here, so a later move back to `sharing: direct`
    // does not switch the fallback on from a stale record.
    if options.sharing != Sharing::Direct && !state.direct_refused.is_empty() {
        state.direct_refused.clear();
        state.save(state_dir)?;
    }
    if !state.conflicts.is_empty() {
        return Err(RemoteError::ConflictsPending {
            count: state.conflicts.len(),
        });
    }

    // A share that commits onto the branch has no proposal to open, stack or
    // amend, so it leaves here before the stacks probe: everything below is
    // about proposals, and asking the forge whether it stacks them would be a
    // question this share never has a use for.
    if let ShareRoute::Direct { fall_back } = share_route(&options, &state) {
        return commit_direct(
            provider,
            spec,
            domain_root,
            domain_name,
            state_dir,
            state,
            options,
            fall_back,
        )
        .await;
    }
    // A direct domain's share that goes as a proposal reaches only the acting
    // login's own proposals, as 0.24.2's direct share reached none.
    if options.sharing == Sharing::Direct {
        refuse_foreign_amend(&state, &options)?;
        if let Some(open) = foreign_proposal_block(&state, options.author_login) {
            return Ok(ProposeOutcome::ProposalOpen {
                number: open.number,
                url: open.url.clone(),
                title: open.title.clone(),
                own: false,
            });
        }
    }

    // Ask the forge once, before any share work: whether this share can stack
    // is a property of the origin, and the answer is cached from here on.
    let stacked_path = stacks_available(
        provider,
        spec,
        &mut state,
        state_dir,
        options.stacks_allowed,
    )
    .await?;

    // 1b. A share naming a proposal is the amend verb: it lands on that
    //     layer's own branch instead of opening a new one. On a stackable
    //     chain that is [`amend_layer`], cascade and all; off it, the number
    //     can only name the one living proposal, and the amend IS the
    //     ordinary update below - merge commit and all - so it falls through.
    if let Some(number) = options.proposal {
        // A repair a previous operation left half-done is finished BEFORE the
        // named layer is resolved - the same entry the new-layer arm below
        // makes, and here for a sharper reason. Retrying the SAME amend is how
        // a person answers an amend whose cascade died half-way, and by then
        // the amended content is already recorded: resolve the target first
        // and the retry detects nothing new, answers NothingToShare and leaves
        // the chain exactly as broken as it found it.
        if stacked_path && chain_is_stacked(&state) {
            finish_pending_repair(provider, spec, &mut state, state_dir).await?;
        }
        // Everything below reads the POST-repair records. A repair settles what
        // left the chain into history, so the vec the number is looked up in
        // shrinks and re-indexes under it, and the refusal that lists what is
        // open owes the same post-repair truth.
        let index = amend_target_index(&state, number, stacked_path)?;
        if stacked_path && chain_is_stacked(&state) {
            return amend_layer(
                provider,
                spec,
                domain_root,
                domain_name,
                state_dir,
                state,
                index,
                title,
                description,
                author_login,
                options,
            )
            .await;
        }
    }

    // 2. What this share is measured against, and the layer it would sit on,
    //    are one question on a stackable chain: the base is the chain tip
    //    (see [`effective_tip_files`]) rather than the trunk, and which
    //    layers make up that tip depends on which of them are still really
    //    open - a gone branch ref settles its layer and the tip shrinks with
    //    it, so the walk down and the detection run together.
    if stacked_path && chain_is_stacked(&state) {
        // A repair a previous operation left half-done - and a chain that came
        // apart without one, which is what a settled gone-top ref leaves - is
        // finished before anything is stacked onto it: growing a chain whose
        // stack still holds a closed member wedges every later link call.
        finish_pending_repair(provider, spec, &mut state, state_dir).await?;
        // Any link still owed to the forge is settled next: growing the
        // chain over an unsettled gap would only widen it.
        retry_stack_link(provider, spec, &mut state, state_dir).await;
    }
    let (local, stack_top) = loop {
        let top = if stacked_path && chain_is_stacked(&state) {
            state
                .proposals
                .iter()
                .rev()
                .find(|p| p.status == ProposalStatus::Open)
                .cloned()
        } else {
            None
        };
        // Off the stacked path, and for a chain that emptied out, a share is
        // measured against the trunk exactly as it always was.
        let base = match top {
            Some(_) => effective_tip_files(&state),
            None => state.files.clone(),
        };
        let local = select_share_files(
            local_changes_off_runtime(
                domain_root,
                base,
                state_dir,
                options.reflection,
                Digests::Exact,
            )
            .await?,
            options.files,
        )?;
        if local.changes.is_empty() {
            return Ok(ProposeOutcome::NothingToShare {
                skipped_large: local.skipped_large,
            });
        }
        let Some(top) = top else {
            break (local, None);
        };
        match provider.branch_ref(spec, &top.branch).await? {
            Some(live_head) => {
                if !head_is_ours(&top, &live_head) {
                    // A reviewer moved the layer this one would sit on;
                    // refuse before any write, naming the top.
                    return Ok(ProposeOutcome::ProposalDiverged {
                        number: top.number,
                        url: top.url.clone(),
                        branch: top.branch.clone(),
                    });
                }
                break (local, Some((top, live_head)));
            }
            None => {
                // The ref is gone: settle this layer exactly as the fallback
                // path settles a gone ref, then go round again - the layer
                // below becomes the new top and leaves the tip as it goes.
                let refreshed = provider.proposal_state(spec, top.number).await?;
                state.proposals.retain(|p| p.number != top.number);
                let mut settled = top.clone();
                settled.status = match refreshed {
                    ProposalState::Merged => ProposalStatus::Merged,
                    ProposalState::Declined | ProposalState::Open => ProposalStatus::Declined,
                };
                settled.pending_head_commit = None;
                state.push_history(settled);
                state.save(state_dir)?;
            }
        }
    };
    if stacked_path && stack_top.is_none() {
        // Nothing is left to stack onto, so the create path below opens a
        // fresh bottom layer and the old chain's stack number goes with the
        // chain it named.
        state.stack_number = None;
    }

    // 3. A declined proposal is superseded by this share: record to history
    //    (keeping Declined) and queue its branch for the same cleanup a
    //    merged one gets.
    settle_declined(provider, spec, &mut state, state_dir).await?;

    // 4a. On a stackable chain a share never rewrites what is already open:
    //     it opens a new layer on top of the one resolved above, so each
    //     share stays reviewable on its own. A chain this machine does not
    //     know as a stack (multi-open residue from before stacking) never
    //     reaches here and falls through to 4b untouched.
    if let Some((top, live_head)) = stack_top {
        return stack_new_layer(
            provider,
            spec,
            domain_root,
            domain_name,
            state_dir,
            state,
            top,
            live_head,
            local,
            title,
            description,
            author_login,
        )
        .await;
    }

    // 4b. An open proposal is updated in place, never paralleled.
    let open = state
        .proposals
        .iter()
        .find(|p| p.status == ProposalStatus::Open)
        .cloned();
    if let Some(prop) = open {
        match provider.branch_ref(spec, &prop.branch).await? {
            Some(live_head) => {
                if !head_is_ours(&prop, &live_head) {
                    // A reviewer pushed commits; refuse before any write.
                    return Ok(ProposeOutcome::ProposalDiverged {
                        number: prop.number,
                        url: prop.url.clone(),
                        branch: prop.branch.clone(),
                    });
                }
                // The live head is one of ours (see `head_is_ours`), so this
                // is an ordinary update. Adopting an interrupted push needs no
                // separate write: `update_open_proposal` rewrites both head
                // fields on the record before it returns.
                return update_open_proposal(
                    provider,
                    spec,
                    domain_root,
                    domain_name,
                    state_dir,
                    state,
                    prop,
                    live_head,
                    local,
                    title,
                    description,
                    author_login,
                )
                .await;
            }
            None => {
                // The ref is gone. Refresh this one proposal's state once:
                // merged or declined take their normal paths; an open PR with
                // no branch is treated as declined. Either way fall through
                // to create.
                let refreshed = provider.proposal_state(spec, prop.number).await?;
                state.proposals.retain(|p| p.number != prop.number);
                let mut settled = prop.clone();
                settled.status = match refreshed {
                    ProposalState::Merged => ProposalStatus::Merged,
                    ProposalState::Declined | ProposalState::Open => ProposalStatus::Declined,
                };
                // A settled record can never be updated again, so any push it
                // was still announcing is over: keep no pending sha in history.
                settled.pending_head_commit = None;
                state.push_history(settled);
                state.save(state_dir)?;
            }
        }
    }

    // 5. Create, as today, plus head_commit/base_commit on the fresh record.
    let collected = collect_changes(
        provider,
        spec,
        domain_root,
        state_dir,
        &local,
        description.text,
    )
    .await?;

    let (added, updated, deleted, indexes) = count_collected(&collected);
    let generated_title = generate_title(added, updated, deleted, indexes, domain_name);
    let effective_title = title.map(str::to_string).unwrap_or(generated_title);
    let summary = generate_summary_line(added, updated, deleted, indexes);

    let tree_sha = provider
        .create_tree(spec, &state.base_commit, &collected.writes)
        .await?;
    crate::progress::committing();
    let commit_sha = provider
        .create_commit(
            spec,
            &effective_title,
            &tree_sha,
            std::slice::from_ref(&state.base_commit),
        )
        .await?;
    let report = open_proposal_on_commit(
        provider,
        spec,
        domain_name,
        state_dir,
        &mut state,
        NewLayer {
            commit_sha,
            collected,
            skipped_large: local.skipped_large,
            title: effective_title,
            summary,
            description,
            author_login,
        },
    )
    .await?;
    Ok(ProposeOutcome::Proposed(report))
}

/// What a share would do, computed without a single provider write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePlan {
    /// What a share run right now would do with the detected changes.
    pub action: PlannedAction,
    /// The local changes a share would carry, exactly as [`propose`] would
    /// detect them against the freshly pulled base - refreshed directory
    /// indexes included, since the share really does carry them. A surface
    /// that lists this splits it with
    /// [`crate::changes::LocalChange::is_generated_index`] and draws the
    /// indexes as one line rather than among the engrams.
    pub changes: crate::changes::LocalChanges,
    /// The caller's title, or the generated one for this change mix. Empty
    /// when there is nothing to title (nothing to share, conflicts pending).
    pub effective_title: String,
    /// How the domain shares, from the options the caller handed down;
    /// `direct` says the plan is about a commit before the action is read.
    pub sharing: Sharing,
    /// One clause on how a direct domain's share goes when it is not the
    /// plain direct commit: [`crate::error::PREVIEW_FALLS_BACK`] while a
    /// refusal is recorded, or the open proposal it goes into
    /// ([`crate::error::preview_proposal_open_note`]). `None` otherwise.
    pub note: Option<String>,
}

/// The single thing a share would do, as [`propose_preview`] classifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedAction {
    /// A share would open a new proposal.
    Create,
    /// A share would stack a new layer on top of this open proposal, leaving
    /// it and every layer below it exactly as they stand.
    StackOnTop {
        /// The top open layer's number, the one the new layer would sit on.
        top_number: u64,
        /// The top open layer's title, so a caller can name what is being
        /// built on without a second lookup.
        top_title: String,
    },
    /// A share would amend this open layer in place, leaving the layers below
    /// it alone and re-basing every layer above it onto the amended head.
    Amend {
        /// The amended layer's number.
        number: u64,
        /// The web URL a human reviews the layer at.
        url: String,
        /// The layer's own title, so a caller can name the proposal it is
        /// about to move without a second lookup - the same reason
        /// [`PlannedAction::StackOnTop`] carries `top_title`.
        title: String,
        /// How many open layers sit above it, each one replayed by the
        /// cascade the amend runs.
        layers_above: usize,
    },
    /// A share would update this open proposal in place.
    Update {
        /// The open proposal's number.
        number: u64,
        /// The web URL a human reviews the proposal at.
        url: String,
    },
    /// Nothing to share.
    NothingToShare,
    /// Conflicts block a share until resolved.
    ConflictsPending {
        /// How many conflicts are still open.
        count: usize,
    },
    /// The open proposal's branch was amended by a reviewer.
    ProposalDiverged {
        /// The open proposal's number.
        number: u64,
        /// The web URL a human reviews the proposal at.
        url: String,
        /// The branch a reviewer moved out from under us.
        branch: String,
    },
    /// A share would commit straight onto this branch.
    Commit {
        /// The connected branch the commit would land on.
        branch: String,
    },
    /// A share would refuse: this proposal is still open. `own` as on
    /// [`ProposeOutcome::ProposalOpen`].
    ProposalOpen {
        /// The open proposal's number.
        number: u64,
        /// The web URL a human reviews the proposal at.
        url: String,
        /// The open proposal's title.
        title: String,
        /// Whether the open proposal is the acting login's own.
        own: bool,
    },
}

/// The read-only twin of [`propose`]: runs the same pull, conflicts guard,
/// change detection and open/declined/divergence classification, but performs
/// no provider write and moves no share record. It DOES perform the pull's
/// writes to the working tree - freshness is part of previewing honestly, and
/// a plan computed against a stale base would name changes a real share would
/// never make. Its pull defers the branch cleanup too: a merge it
/// consumes is queued, and the share or the next sync moves the pull requests
/// off that branch and deletes it.
///
/// On a stackable chain it walks the open layers down exactly as [`propose`]
/// does, skipping each layer whose branch ref is gone (a share settles those
/// and stacks onto the layer below) and dropping it out of the chain tip it
/// then detects against, so both the named action and the change list match
/// the share the plan describes.
///
/// `domain_name` plays the same role it plays in [`propose`]: it is what the
/// generated title calls the domain when the caller supplies none. Of
/// `options` a preview reads the title and the file selection: a description
/// is only ever written by a real share, and previewing writes nothing. The
/// selection is applied exactly as the share would apply it, refusal for an
/// unknown path included, so a plan describes the share it is a plan of
/// rather than the whole delta standing behind it.
pub async fn propose_preview(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    options: ShareOptions<'_>,
) -> Result<SharePlan, RemoteError> {
    pull_with(provider, spec, domain_root, state_dir, BranchCleanup::Defer).await?;
    let state = OriginState::load(state_dir)?.ok_or_else(|| {
        RemoteError::Refused(
            "this domain has no origin state; add the domain from its origin first".to_string(),
        )
    })?;
    // The route the share would take, decided the way the share decides it.
    // The direct plan is computed off state alone: nothing in
    // [`preview_as_proposal`] is about a commit onto the connected branch.
    if let ShareRoute::Direct { fall_back } = share_route(&options, &state) {
        let mut plan =
            preview_direct(spec, domain_root, domain_name, state_dir, &state, options).await?;
        if fall_back && matches!(plan.action, PlannedAction::Commit { .. }) {
            plan.note = Some(crate::error::PREVIEW_FALLS_BACK.to_string());
        }
        return Ok(plan);
    }
    // The same guard [`propose`] runs before any proposal work, and in the
    // same order: the share refuses for pending conflicts before it looks at
    // anybody's proposal, so with conflicts the plan below reports them.
    if options.sharing == Sharing::Direct && state.conflicts.is_empty() {
        refuse_foreign_amend(&state, &options)?;
        if let Some(open) = foreign_proposal_block(&state, options.author_login) {
            return Ok(SharePlan {
                action: PlannedAction::ProposalOpen {
                    number: open.number,
                    url: open.url.clone(),
                    title: open.title.clone(),
                    own: false,
                },
                changes: select_share_files(
                    local_changes_off_runtime(
                        domain_root,
                        effective_tip_files(&state),
                        state_dir,
                        options.reflection,
                        Digests::Exact,
                    )
                    .await?,
                    options.files,
                )?,
                effective_title: String::new(),
                sharing: Sharing::Direct,
                note: None,
            });
        }
    }
    // The open proposal a direct domain's share goes into because a refusal
    // is recorded. A share naming that proposal amends it and opens nothing,
    // and one that asked for a proposal chose the route itself, so neither
    // gets the note.
    let own_open = (options.sharing == Sharing::Direct
        && options.as_proposal.is_none()
        && options.proposal.is_none()
        && state.direct_refusal_for(options.author_login).is_some())
    .then(|| own_open_proposal(&state, options.author_login).map(|p| p.number))
    .flatten();
    let mut plan = preview_as_proposal(
        provider,
        spec,
        domain_root,
        domain_name,
        state_dir,
        state,
        options,
    )
    .await?;
    // The note says what the share will do, so a plan that opens or stacks
    // nothing (nothing to share, conflicts, a diverged proposal) carries none.
    let opens = matches!(
        plan.action,
        PlannedAction::Update { .. } | PlannedAction::StackOnTop { .. } | PlannedAction::Create
    );
    if let (Some(number), true) = (own_open, opens) {
        plan.note = Some(crate::error::preview_proposal_open_note(number));
    }
    Ok(plan)
}

/// [`propose_preview`] for a share that goes as a proposal: the proposal
/// domain's plan, and a direct domain's when the route sends it there.
async fn preview_as_proposal(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    mut state: OriginState,
    options: ShareOptions<'_>,
) -> Result<SharePlan, RemoteError> {
    let title = options.title;
    // The same capability question a real share asks, and the same cached
    // answer: a preview that guessed would name an action the share then
    // would not take.
    let stacked_path = stacks_available(
        provider,
        spec,
        &mut state,
        state_dir,
        options.stacks_allowed,
    )
    .await?;

    // A share naming a layer is the amend verb, previewed the same way it is
    // validated: the number must be an open layer (and, off the stacked path,
    // the one living proposal), and what it would carry is the work standing
    // against the chain tip - the layer's own recorded files are already
    // proposed and are not this share's doing.
    if let Some(number) = options.proposal {
        let index = amend_target_index(&state, number, stacked_path)?;
        let stacked = stacked_path && chain_is_stacked(&state);
        let base = if stacked {
            effective_tip_files(&state)
        } else {
            state.files.clone()
        };
        let local = select_share_files(
            local_changes_off_runtime(
                domain_root,
                base,
                state_dir,
                options.reflection,
                Digests::Exact,
            )
            .await?,
            options.files,
        )?;
        if !state.conflicts.is_empty() {
            return Ok(SharePlan {
                action: PlannedAction::ConflictsPending {
                    count: state.conflicts.len(),
                },
                changes: local,
                effective_title: String::new(),
                sharing: Sharing::Proposal,
                note: None,
            });
        }
        // Read-only, and the same question the amend asks before its first
        // write: a layer above that cannot be replayed refuses the share, so
        // the preview must refuse too rather than promise an Amend. The share
        // raises this exact error, so the preview raises it rather than
        // inventing a plan classification for it.
        ensure_replayable(&state, index + 1)?;
        // The same probe the amend makes, in the same order, so a preview
        // never promises an amend the share then refuses.
        let layer = &state.proposals[index];
        let diverged = match provider.branch_ref(spec, &layer.branch).await? {
            Some(live_head) if head_is_ours(layer, &live_head) => None,
            Some(_) => Some(PlannedAction::ProposalDiverged {
                number: layer.number,
                url: layer.url.clone(),
                branch: layer.branch.clone(),
            }),
            None => return Err(branch_gone(layer)),
        };
        if diverged.is_none() && local.changes.is_empty() {
            return Ok(SharePlan {
                action: PlannedAction::NothingToShare,
                changes: local,
                effective_title: String::new(),
                sharing: Sharing::Proposal,
                note: None,
            });
        }
        let (added, updated, deleted, indexes) = count_changes(&local);
        let effective_title = title
            .map(str::to_string)
            .unwrap_or_else(|| generate_title(added, updated, deleted, indexes, domain_name));
        if let Some(action) = diverged {
            return Ok(SharePlan {
                action,
                changes: local,
                effective_title,
                sharing: Sharing::Proposal,
                note: None,
            });
        }
        let layers_above = state.proposals[index + 1..]
            .iter()
            .filter(|p| p.status == ProposalStatus::Open)
            .count();
        return Ok(SharePlan {
            action: PlannedAction::Amend {
                number: layer.number,
                url: layer.url.clone(),
                title: layer.title.clone(),
                layers_above,
            },
            changes: local,
            effective_title,
            sharing: Sharing::Proposal,
            note: None,
        });
    }

    // The stacked walk, read-only: `propose` settles a layer whose branch ref
    // is gone and stacks onto the one below, so a preview walks down the same
    // way and drops each vanished layer out of the tip it detects against. A
    // share naming a layer to amend is a different action, and not this one.
    let stacked = stacked_path && chain_is_stacked(&state) && options.proposal.is_none();
    let mut surviving: Vec<&Proposal> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .collect();
    let mut stacked_action = None;
    if stacked {
        while let Some(top) = surviving.last().copied() {
            match provider.branch_ref(spec, &top.branch).await? {
                Some(live_head) if head_is_ours(top, &live_head) => {
                    stacked_action = Some(PlannedAction::StackOnTop {
                        top_number: top.number,
                        top_title: top.title.clone(),
                    });
                    break;
                }
                Some(_) => {
                    stacked_action = Some(PlannedAction::ProposalDiverged {
                        number: top.number,
                        url: top.url.clone(),
                        branch: top.branch.clone(),
                    });
                    break;
                }
                // Gone: a real share would settle this record, so its files
                // leave the tip and the layer below becomes the top.
                None => {
                    surviving.pop();
                }
            }
        }
    }

    // Detection runs against the chain tip whenever the walk above found a
    // chain, and against the trunk otherwise - the same base the share the
    // plan describes would use. A diverged top counts as a chain like any
    // other: that share writes nothing, but the changes it reports are still
    // the work standing on the chain, never the whole chain re-read against
    // the trunk.
    let base = if stacked_action.is_some() {
        tip_files_over(&state.files, &surviving)
    } else {
        state.files.clone()
    };
    let local = select_share_files(
        local_changes_off_runtime(
            domain_root,
            base,
            state_dir,
            options.reflection,
            Digests::Exact,
        )
        .await?,
        options.files,
    )?;

    if !state.conflicts.is_empty() {
        return Ok(SharePlan {
            action: PlannedAction::ConflictsPending {
                count: state.conflicts.len(),
            },
            changes: local,
            effective_title: String::new(),
            sharing: Sharing::Proposal,
            note: None,
        });
    }
    if local.changes.is_empty() {
        return Ok(SharePlan {
            action: PlannedAction::NothingToShare,
            changes: local,
            effective_title: String::new(),
            sharing: Sharing::Proposal,
            note: None,
        });
    }

    let (added, updated, deleted, indexes) = count_changes(&local);
    let effective_title = title
        .map(str::to_string)
        .unwrap_or_else(|| generate_title(added, updated, deleted, indexes, domain_name));

    if let Some(action) = stacked_action {
        return Ok(SharePlan {
            action,
            changes: local,
            effective_title,
            sharing: Sharing::Proposal,
            note: None,
        });
    }

    // The fallback classification: a declined record would be superseded (so
    // it reads as Create), an open one is an Update unless a reviewer amended
    // its branch, and a gone ref would be re-created.
    let open = state
        .proposals
        .iter()
        .find(|p| p.status == ProposalStatus::Open);
    let action = match open {
        None => PlannedAction::Create,
        Some(prop) => match provider.branch_ref(spec, &prop.branch).await? {
            Some(live_head) => {
                // The same acceptance `propose` applies, including the
                // interrupted-update case: a preview that called our own
                // half-finished push a divergence would send the caller to
                // withdraw a proposal the next share heals by itself.
                if head_is_ours(prop, &live_head) {
                    PlannedAction::Update {
                        number: prop.number,
                        url: prop.url.clone(),
                    }
                } else {
                    PlannedAction::ProposalDiverged {
                        number: prop.number,
                        url: prop.url.clone(),
                        branch: prop.branch.clone(),
                    }
                }
            }
            None => PlannedAction::Create,
        },
    };
    Ok(SharePlan {
        action,
        changes: local,
        effective_title,
        sharing: Sharing::Proposal,
        note: None,
    })
}

/// Settle every declined record into history and queue its branch: a declined
/// proposal is superseded by whatever share comes next. The branch goes once no
/// open pull request uses it ([`retire_branches`], run here when anything was
/// declined).
async fn settle_declined(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
    state_dir: &Path,
) -> Result<(), RemoteError> {
    let declined: Vec<Proposal> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Declined)
        .cloned()
        .collect();
    if declined.is_empty() {
        return Ok(());
    }
    for prop in &declined {
        // Where its pull requests belong, read before the record leaves.
        let onto = merged_into(state, prop.number);
        queue_retired(state, prop, RetireWhy::Declined, onto);
    }
    for prop in &declined {
        state.proposals.retain(|p| p.number != prop.number);
        state.push_history(prop.clone());
    }
    state.save(state_dir)?;
    retire_branches(provider, spec, state, state_dir).await;
    Ok(())
}

/// The first open record from the top: the top open layer of a stack, or the
/// one living proposal.
fn open_proposal(state: &OriginState) -> Option<&Proposal> {
    state
        .proposals
        .iter()
        .rev()
        .find(|p| p.status == ProposalStatus::Open)
}

/// The newest open proposal of `login`: one whose recorded
/// [`Proposal::author_login`] is that login. A record with no login (shared
/// before logins were recorded, or on a credential that names nobody) cannot
/// be told apart from anyone's, so it counts as every login's own, which is
/// how every proposal counted before logins did.
fn own_open_proposal<'s>(state: &'s OriginState, login: Option<&str>) -> Option<&'s Proposal> {
    state.proposals.iter().rev().find(|p| {
        p.status == ProposalStatus::Open
            && (p.author_login.is_none() || p.author_login.as_deref() == login)
    })
}

/// The open proposal that blocks a proposal share by `login` on a direct
/// domain: the newest open one, when proposals are open here and none of them
/// is `login`'s own (see [`own_open_proposal`]). Such a share would otherwise
/// update or stack on another person's proposal.
fn foreign_proposal_block<'s>(state: &'s OriginState, login: Option<&str>) -> Option<&'s Proposal> {
    match own_open_proposal(state, login) {
        Some(_) => None,
        None => open_proposal(state),
    }
}

/// Refuses, on a direct domain, a share that names another login's proposal
/// to amend, with [`DIRECT_NO_AMEND`], whatever the forge and whatever
/// `as_proposal` says. A record with no login is everyone's, as in
/// [`own_open_proposal`].
fn refuse_foreign_amend(
    state: &OriginState,
    options: &ShareOptions<'_>,
) -> Result<(), RemoteError> {
    let Some(number) = options.proposal else {
        return Ok(());
    };
    let foreign = state.proposals.iter().any(|p| {
        p.number == number
            && p.author_login
                .as_deref()
                .is_some_and(|author| Some(author) != options.author_login)
    });
    if foreign {
        return Err(RemoteError::Refused(DIRECT_NO_AMEND.to_string()));
    }
    Ok(())
}

/// The commit message of a direct share: the title alone, or the title, a
/// blank line and the description. No generated body: that text is a pull
/// request body, and a commit carries its file list in its tree.
fn commit_message(title: &str, description: Description<'_>) -> String {
    let parts: Vec<&str> = [description.text, description.note]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return title.to_string();
    }
    format!("{title}\n\n{}", parts.join("\n\n"))
}

/// A share's description as every body it writes reads it: the caller's own
/// text (`None` for the generated body) and a note the caller wants at the
/// end of whichever body that is.
///
/// One value rather than two parameters, so the five places a share writes a
/// pull request body or a commit message cannot take one and forget the
/// other.
#[derive(Debug, Clone, Copy, Default)]
struct Description<'a> {
    text: Option<&'a str>,
    note: Option<&'a str>,
}

impl<'a> Description<'a> {
    /// The description `options` carries.
    fn of(options: &ShareOptions<'a>) -> Description<'a> {
        Description {
            text: options.description,
            note: options.note,
        }
    }

    /// The pull request body: the caller's text, or `generated` when there
    /// is none, then the note on a paragraph of its own.
    fn body(self, generated: impl FnOnce() -> String) -> String {
        let mut body = self.text.map(str::to_string).unwrap_or_else(generated);
        if let Some(note) = self.note.map(str::trim).filter(|note| !note.is_empty()) {
            let kept = body.trim_end().len();
            body.truncate(kept);
            body.push_str("\n\n");
            body.push_str(note);
            body.push('\n');
        }
        body
    }
}

/// The read-only twin of [`commit_direct`]: what a direct share would do,
/// with no provider call at all. No stacks probe is made - a direct share
/// never asks the forge whether it stacks - and the protected-branch answer
/// is the share's alone, since finding out needs a write.
async fn preview_direct(
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    state: &OriginState,
    options: ShareOptions<'_>,
) -> Result<SharePlan, RemoteError> {
    // Against the chain tip, as the commit does (see [`commit_direct`]).
    let local = select_share_files(
        local_changes_off_runtime(
            domain_root,
            effective_tip_files(state),
            state_dir,
            options.reflection,
            Digests::Exact,
        )
        .await?,
        options.files,
    )?;
    let plan = |action: PlannedAction, effective_title: String| SharePlan {
        action,
        changes: local.clone(),
        effective_title,
        sharing: Sharing::Direct,
        note: None,
    };
    if !state.conflicts.is_empty() {
        return Ok(plan(
            PlannedAction::ConflictsPending {
                count: state.conflicts.len(),
            },
            String::new(),
        ));
    }
    if options.proposal.is_some() {
        return Err(RemoteError::Refused(DIRECT_NO_AMEND.to_string()));
    }
    if let Some(open) = own_open_proposal(state, options.author_login) {
        return Ok(plan(
            PlannedAction::ProposalOpen {
                number: open.number,
                url: open.url.clone(),
                title: open.title.clone(),
                own: true,
            },
            String::new(),
        ));
    }
    if local.changes.is_empty() {
        return Ok(plan(PlannedAction::NothingToShare, String::new()));
    }
    let (added, updated, deleted, indexes) = count_changes(&local);
    let effective_title = options
        .title
        .map(str::to_string)
        .unwrap_or_else(|| generate_title(added, updated, deleted, indexes, domain_name));
    Ok(plan(
        PlannedAction::Commit {
            branch: spec.branch.clone(),
        },
        effective_title,
    ))
}

/// What a fresh bottom-layer proposal is opened from: a commit already built
/// on the base, and the changes it carries.
struct NewLayer<'a> {
    commit_sha: String,
    collected: CollectedChanges,
    skipped_large: Vec<(String, u64)>,
    title: String,
    summary: String,
    description: Description<'a>,
    author_login: Option<&'a str>,
}

/// Opens a proposal on `layer`'s commit: a share branch at it, the pull
/// request, the record. The create path of [`propose`] and the fallback of
/// [`commit_direct`] both end here, so a fallback reuses the commit the
/// direct attempt already built.
async fn open_proposal_on_commit(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_name: &str,
    state_dir: &Path,
    state: &mut OriginState,
    layer: NewLayer<'_>,
) -> Result<ProposeReport, RemoteError> {
    let NewLayer {
        commit_sha,
        collected,
        skipped_large,
        title,
        summary,
        description,
        author_login,
    } = layer;
    let body = description.body(|| generate_body(&summary, &collected.entries, domain_name));
    let branch = share_branch_name(domain_name);
    provider.create_branch(spec, &branch, &commit_sha).await?;
    let handle = provider
        .create_proposal(
            spec,
            &ProposalRequest {
                title: title.clone(),
                body,
                branch: branch.clone(),
                base_branch: spec.branch.clone(),
            },
        )
        .await?;
    state.proposals.push(Proposal {
        number: handle.number,
        url: handle.url.clone(),
        branch: branch.clone(),
        title,
        created_at: time::now(),
        status: ProposalStatus::Open,
        files: collected.files,
        head_commit: Some(commit_sha),
        // A fresh record carries no half-finished push: the create path either
        // opened the proposal on this commit or failed before recording it.
        pending_head_commit: None,
        base_commit: Some(state.base_commit.clone()),
        review_state: None,
        feedback: Vec::new(),
        updated_at: None,
        author_login: author_login.map(str::to_string),
    });
    state.save(state_dir)?;
    Ok(ProposeReport {
        url: handle.url,
        number: handle.number,
        branch,
        added: collected.added,
        updated: collected.updated,
        deleted: collected.deleted,
        skipped_large,
        summary,
        // A bottom layer is not stacked onto anything: the chain starts here.
        stack_number: None,
        stack_position: None,
    })
}

/// A direct share: the selected files as one commit onto the connected
/// branch, with one pull and one retry when the branch moved underneath.
///
/// Runs after [`propose`]'s own pull, state load and conflicts guard. Every
/// refusal before the first blob is a success-shaped outcome or a teaching
/// refusal; blobs, trees and commits created before a forge refusal are
/// unreachable objects the forge collects, the same residue the proposal
/// path leaves when `create_proposal` fails after `create_branch`. A fallback
/// that fails in `create_proposal` after its `create_branch` leaves that share
/// branch on the forge with no record naming it, as the proposal path does;
/// the refusal is saved, and the base and the local changes stay as they
/// were, so the next share falls back again on a fresh branch.
#[allow(clippy::too_many_arguments)]
async fn commit_direct(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    mut state: OriginState,
    options: ShareOptions<'_>,
    fall_back: bool,
) -> Result<ProposeOutcome, RemoteError> {
    if options.proposal.is_some() {
        return Err(RemoteError::Refused(DIRECT_NO_AMEND.to_string()));
    }
    settle_declined(provider, spec, &mut state, state_dir).await?;
    if let Some(open) = own_open_proposal(&state, options.author_login) {
        return Ok(ProposeOutcome::ProposalOpen {
            number: open.number,
            url: open.url.clone(),
            title: open.title.clone(),
            own: true,
        });
    }
    // Detected against the chain tip, not the trunk: another person's open
    // proposal carries files of the same folder, and a direct commit must not
    // put them on the branch past their review. With nothing open the tip is
    // the trunk.
    let mut local = select_share_files(
        local_changes_off_runtime(
            domain_root,
            effective_tip_files(&state),
            state_dir,
            options.reflection,
            Digests::Exact,
        )
        .await?,
        options.files,
    )?;
    if local.changes.is_empty() {
        return Ok(ProposeOutcome::NothingToShare {
            skipped_large: local.skipped_large,
        });
    }
    let mut retried = false;
    loop {
        let collected = collect_changes(
            provider,
            spec,
            domain_root,
            state_dir,
            &local,
            options.description,
        )
        .await?;
        let (added, updated, deleted, indexes) = count_collected(&collected);
        let effective_title = options
            .title
            .map(str::to_string)
            .unwrap_or_else(|| generate_title(added, updated, deleted, indexes, domain_name));
        let summary = generate_summary_line(added, updated, deleted, indexes);
        let message = commit_message(&effective_title, Description::of(&options));
        let tree_sha = provider
            .create_tree(spec, &state.base_commit, &collected.writes)
            .await?;
        crate::progress::committing();
        let commit_sha = provider
            .create_commit(
                spec,
                &message,
                &tree_sha,
                std::slice::from_ref(&state.base_commit),
            )
            .await?;
        match provider
            .update_branch(spec, &spec.branch, &commit_sha, false)
            .await
        {
            Ok(()) => {
                let url = provider.commit_url(spec, &commit_sha);
                // A commit that landed is the proof that direct commits work
                // for this login again; the same save records both. Another
                // login's refusal stays: this commit proves nothing for them.
                let refusal_cleared = state.clear_direct_refusal(options.author_login);
                advance_base_after_commit(
                    &mut state,
                    state_dir,
                    &commit_sha,
                    url.clone(),
                    &effective_title,
                    options.author_login,
                    &collected,
                )?;
                return Ok(ProposeOutcome::Committed(CommitReport {
                    sha: commit_sha,
                    url,
                    branch: spec.branch.clone(),
                    added: collected.added,
                    updated: collected.updated,
                    deleted: collected.deleted,
                    skipped_large: local.skipped_large,
                    summary,
                    refusal_cleared,
                }));
            }
            Err(RemoteError::NotFastForward { branch }) if !retried => {
                retried = true;
                // Somebody pushed between our pull and our update: pull once
                // more and rebuild on the new head. Only a team domain whose
                // pull follows the live branch ever gets here - a review-mode
                // domain pulls a pinned head, and its own probe refuses a
                // moved head with SHARE_HEAD_MOVED before any update_branch
                // is tried. An up-to-date pull here therefore means the move
                // is one this provider cannot see, which is answered at once
                // rather than retried into the same refusal.
                let report = pull(provider, spec, domain_root, state_dir).await?;
                if report.up_to_date {
                    return Ok(ProposeOutcome::BranchMoved { branch });
                }
                state = OriginState::load(state_dir)?.ok_or_else(|| {
                    RemoteError::Refused(
                        "this domain has no origin state; add the domain from its origin first"
                            .to_string(),
                    )
                })?;
                if !state.conflicts.is_empty() {
                    return Err(RemoteError::ConflictsPending {
                        count: state.conflicts.len(),
                    });
                }
                local = select_share_files(
                    local_changes_off_runtime(
                        domain_root,
                        effective_tip_files(&state),
                        state_dir,
                        options.reflection,
                        Digests::Exact,
                    )
                    .await?,
                    options.files,
                )?;
                if local.changes.is_empty() {
                    return Ok(ProposeOutcome::NothingToShare {
                        skipped_large: local.skipped_large,
                    });
                }
            }
            Err(RemoteError::NotFastForward { branch }) => {
                return Ok(ProposeOutcome::BranchMoved { branch });
            }
            Err(RemoteError::BranchProtected { branch, message }) => {
                // A fact about this login, not about the domain: the
                // MANIFEST stays as the team wrote it.
                state.record_direct_refusal(DirectRefusal {
                    login: options.author_login.map(str::to_string),
                    branch: branch.clone(),
                    message: message.clone(),
                    refused_at: time::now(),
                });
                // Remembering the refusal only spares the next share a try at
                // the branch. A save that fails must not cost the person the
                // answer, so it is logged and the refusal is answered anyway.
                // The fallback below saves again through
                // `open_proposal_on_commit` and reports its own failure.
                if let Err(e) = state.save(state_dir) {
                    tracing::warn!(
                        "the refused direct commit on {branch} could not be remembered: {e}"
                    );
                }
                if !fall_back {
                    let offers_proposal =
                        foreign_proposal_block(&state, options.author_login).is_none();
                    return Ok(ProposeOutcome::BranchProtected {
                        branch,
                        message,
                        offers_proposal,
                    });
                }
                // The same changes, as a proposal, on the commit already built.
                // It is a fresh bottom layer: no open layer is left (an open
                // one returned ProposalOpen above), so a stack number still
                // recorded names a dead chain and goes with it, as on the
                // create path of [`propose`].
                state.stack_number = None;
                state.stack_link_pending = false;
                let report = open_proposal_on_commit(
                    provider,
                    spec,
                    domain_name,
                    state_dir,
                    &mut state,
                    NewLayer {
                        commit_sha,
                        collected,
                        skipped_large: local.skipped_large,
                        title: effective_title,
                        summary,
                        description: Description::of(&options),
                        author_login: options.author_login,
                    },
                )
                .await?;
                return Ok(ProposeOutcome::FellBack {
                    report,
                    refused_branch: branch,
                });
            }
            Err(e) => return Err(e),
        }
    }
}

/// The state update after a direct commit landed, in one save: the base is
/// our commit, the base copies and stamps are the pushed bytes (the advance a
/// pull makes for the paths it applied, made here for the paths we pushed),
/// the ETag is dropped so the next probe reads the head unconditionally, and
/// the commit joins `direct_shares`.
#[allow(clippy::too_many_arguments)]
fn advance_base_after_commit(
    state: &mut OriginState,
    state_dir: &Path,
    commit_sha: &str,
    url: Option<String>,
    title: &str,
    author_login: Option<&str>,
    collected: &CollectedChanges,
) -> Result<(), RemoteError> {
    // Removals first: on a case-insensitive file system a deleted base copy
    // and an added one that differ only in case are one file, and removing
    // after the write would take the new copy with it. No share carries such
    // a pair today, so the order only keeps that from mattering later.
    for path in &collected.deleted {
        state::remove_base_file(state_dir, path)?;
        state.forget_base(path);
    }
    for (path, bytes) in collected
        .entries
        .added
        .iter()
        .chain(&collected.entries.updated)
    {
        state::write_base_file(state_dir, path, bytes)?;
        state.record_base(path, bytes);
    }
    state.base_commit = commit_sha.to_string();
    state.ref_etag = None;
    state.last_checked = Some(time::now());
    state.push_direct_share(DirectShare {
        sha: commit_sha.to_string(),
        url,
        title: title.to_string(),
        shared_at: time::now(),
        author_login: author_login.map(str::to_string),
        files: collected.files.clone(),
    });
    state.save(state_dir)
}

/// Writes the folder at `paths` from the base copies: the write a pull would
/// have made for a commit that just landed. A path with no base copy is
/// removed from the folder. Every path goes through `checked_working_path`,
/// so a crafted path is refused rather than joined.
pub fn materialise_base_paths(
    domain_root: &Path,
    state_dir: &Path,
    paths: &[String],
) -> Result<(), RemoteError> {
    for rel in paths {
        let wt_path = checked_working_path(state_dir, domain_root, rel)?;
        match state::read_base_file(state_dir, rel)? {
            Some(bytes) => write_working_file(&wt_path, &bytes)?,
            None => remove_working_file(&wt_path)?,
        }
    }
    Ok(())
}

/// The (added, updated, deleted) counts of the real work in a detected change
/// set, with the generated directory indexes counted separately as a fourth
/// number.
///
/// The split is what keeps a generated title honest. A share carries its
/// folder listings so the team repository stays browsable, but calling two
/// refreshed listings "2 new engrams" on the pull request would be a plain
/// falsehood, and it is the first thing a reviewer reads.
fn count_changes(local: &crate::changes::LocalChanges) -> (usize, usize, usize, usize) {
    let mut counts = (0usize, 0usize, 0usize, 0usize);
    for change in &local.changes {
        if change.is_generated_index() {
            counts.3 += 1;
            continue;
        }
        match change {
            LocalChange::Added { .. } => counts.0 += 1,
            LocalChange::Modified { .. } => counts.1 += 1,
            LocalChange::Deleted { .. } => counts.2 += 1,
        }
    }
    counts
}

/// The same split over the path lists a collected share carries: how many of
/// each kind are real work, and how many generated directory indexes ride along
/// across all three.
fn count_collected(collected: &CollectedChanges) -> (usize, usize, usize, usize) {
    let work = |paths: &[String]| {
        paths
            .iter()
            .filter(|p| !crystalline_core::is_index_path(p))
            .count()
    };
    let indexes = |paths: &[String]| paths.len() - work(paths);
    (
        work(&collected.added),
        work(&collected.updated),
        work(&collected.deleted),
        indexes(&collected.added) + indexes(&collected.updated) + indexes(&collected.deleted),
    )
}

/// Everything a share commit is built from, collected in one pass over the
/// detected local changes: the tree writes (blobs already uploaded), the
/// proposal file records, the per-kind path lists and the body entries.
struct CollectedChanges {
    writes: Vec<TreeWrite>,
    files: Vec<ProposedFile>,
    added: Vec<String>,
    updated: Vec<String>,
    deleted: Vec<String>,
    entries: ChangeEntries,
}

/// Keeps a local copy of `bytes`, the content a share is about to propose at
/// `path`, so a later discard can put the file back to it without asking
/// GitHub (see [`state::write_proposed_copy`]).
///
/// A share never fails over this cache: a copy that cannot be written is a
/// warning, and a discard of that path falls back to fetching the blob the
/// record names.
fn keep_proposed_copy(state_dir: &Path, path: &str, bytes: &[u8]) {
    if let Err(e) = state::write_proposed_copy(state_dir, bytes) {
        tracing::warn!("could not keep a local copy of {path} for its proposal: {e}");
    }
}

/// Prunes the copies of proposed files down to what the state saved under
/// `state_dir` still carries ([`state::proposed_copies_kept`]).
///
/// Run at the end of every public writer that changes the proposal records
/// (a share, a pull, a withdrawal, a subscribe), whether it succeeded or
/// failed: a failed share may have kept copies for a record it never saved.
/// It reads the state back from disk, so it keeps exactly what was saved. A
/// state that cannot be read skips the prune, and a prune that fails is only
/// logged: a missed prune costs disk space, never a wrong restore, since
/// every copy is checked against its name when it is read.
fn prune_proposed_copies_after(state_dir: &Path) {
    let keep = match OriginState::load(state_dir) {
        Ok(Some(state)) => state::proposed_copies_kept(&state),
        Ok(None) => BTreeSet::new(),
        Err(e) => {
            tracing::debug!("not pruning the proposed copies: the state did not load: {e}");
            return;
        }
    };
    if let Err(e) = state::prune_proposed_copies(state_dir, &keep) {
        tracing::debug!("pruning the proposed copies failed: {e}");
    }
}

/// How a share sends `bytes`: UTF-8 text with no NUL inline in the tree
/// write, with the blob sha it will get worked out here ([`git_blob_sha`]),
/// so text costs no blob call; anything else as a blob upload. The sha is the one
/// GitHub gives the file either way, so a share records it before the tree
/// is written.
pub(crate) async fn tree_content(
    provider: &dyn Provider,
    spec: &OriginSpec,
    bytes: &[u8],
) -> Result<TreeContent, RemoteError> {
    // A NUL is valid UTF-8, but nothing promises GitHub keeps it unchanged
    // in a JSON tree body, so such a file goes as a blob like any binary.
    match std::str::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Ok(TreeContent::Text {
            content: text.to_string(),
            blob_sha: git_blob_sha(bytes),
        }),
        _ => Ok(TreeContent::Blob {
            blob_sha: provider.create_blob(spec, bytes).await?,
        }),
    }
}

/// Sends every added or modified local file ([`tree_content`]: text inline,
/// anything else as a blob upload) and collects everything both share
/// paths, opening a new proposal and updating the open one, build their
/// commit and their proposal body from.
async fn collect_changes(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    local: &crate::changes::LocalChanges,
    description: Option<&str>,
) -> Result<CollectedChanges, RemoteError> {
    crate::progress::uploading(
        local
            .changes
            .iter()
            .filter(|change| !matches!(change, LocalChange::Deleted { .. }))
            .count(),
    );
    let mut out = CollectedChanges {
        writes: Vec::new(),
        files: Vec::new(),
        added: Vec::new(),
        updated: Vec::new(),
        deleted: Vec::new(),
        entries: ChangeEntries::default(),
    };

    for change in &local.changes {
        match change {
            LocalChange::Added { path, .. } => {
                let wt_path = checked_working_path(state_dir, domain_root, local.disk_path(path))?;
                let bytes = read_working_file(&wt_path)?;
                // The digest of the bytes this share sends, not the one the
                // detection saw: a write in between would otherwise leave a
                // record naming content the proposal does not carry.
                let sha256 = state::sha256_hex(&bytes);
                keep_proposed_copy(state_dir, path, &bytes);
                let size = bytes.len() as u64;
                let write = tree_content(provider, spec, &bytes).await?;
                if matches!(write, TreeContent::Blob { .. }) {
                    crate::progress::sent(1);
                }
                let blob_sha = write.blob_sha().map(str::to_string);
                out.writes.push(TreeWrite {
                    path: to_repo_relative(path, spec.subpath.as_deref()),
                    write,
                });
                out.entries.added.push((path.clone(), bytes));
                out.added.push(path.clone());
                out.files.push(ProposedFile {
                    path: path.clone(),
                    change: ProposedChange::Added,
                    sha256: Some(sha256),
                    blob_sha,
                    size: Some(size),
                });
            }
            LocalChange::Modified { path, .. } => {
                let wt_path = checked_working_path(state_dir, domain_root, local.disk_path(path))?;
                let bytes = read_working_file(&wt_path)?;
                // As above: the digest of what is sent.
                let sha256 = state::sha256_hex(&bytes);
                keep_proposed_copy(state_dir, path, &bytes);
                let size = bytes.len() as u64;
                let write = tree_content(provider, spec, &bytes).await?;
                if matches!(write, TreeContent::Blob { .. }) {
                    crate::progress::sent(1);
                }
                let blob_sha = write.blob_sha().map(str::to_string);
                out.writes.push(TreeWrite {
                    path: to_repo_relative(path, spec.subpath.as_deref()),
                    write,
                });
                out.entries.updated.push((path.clone(), bytes));
                out.updated.push(path.clone());
                out.files.push(ProposedFile {
                    path: path.clone(),
                    change: ProposedChange::Modified,
                    sha256: Some(sha256),
                    blob_sha,
                    size: Some(size),
                });
            }
            LocalChange::Deleted { path } => {
                out.writes.push(TreeWrite {
                    path: to_repo_relative(path, spec.subpath.as_deref()),
                    write: TreeContent::Delete,
                });
                // Only worth reading back the retired file's last known
                // content (for its engram title in the generated body) when
                // there is a generated body to put it in at all.
                if description.is_none() {
                    let base_content = state::read_base_file(state_dir, path)?;
                    out.entries.deleted.push((path.clone(), base_content));
                }
                out.deleted.push(path.clone());
                out.files.push(ProposedFile {
                    path: path.clone(),
                    change: ProposedChange::Deleted,
                    sha256: None,
                    blob_sha: None,
                    size: None,
                });
            }
        }
    }

    Ok(out)
}

/// Whether `live_head` is a commit this machine put on the proposal branch,
/// which is what separates an ordinary update from a reviewer's amendment.
///
/// Three ways it is ours, and every other head is a divergence:
///
/// 1. it equals the recorded [`Proposal::head_commit`] - the settled case, the
///    branch is exactly where the last completed share left it;
/// 2. it equals [`Proposal::pending_head_commit`] - our own interrupted
///    update: the branch move landed and the step after it did not, so the
///    record never caught up. Adopting it is the only outcome that can heal,
///    since retrying is what a caller does and a retry that still refused
///    would refuse forever;
/// 3. no head was ever recorded (`head_commit` is `None`) - a record written
///    before the field existed, adopted silently because there is nothing to
///    compare against.
fn head_is_ours(prop: &Proposal, live_head: &str) -> bool {
    match &prop.head_commit {
        None => true,
        Some(recorded) => {
            recorded == live_head || prop.pending_head_commit.as_deref() == Some(live_head)
        }
    }
}

/// Updates the one open proposal in place: a new commit on its branch (a
/// merge commit when the base advanced), the ref fast-forwarded, the PR body
/// regenerated (title PATCHed only when the caller supplied one) and the
/// record rewritten. The tree is built on the CURRENT base commit's tree -
/// the fresh pull inside [`propose`] guarantees local content already carries
/// everything merged upstream - so the new tree is complete on its own.
#[allow(clippy::too_many_arguments)]
async fn update_open_proposal(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    mut state: OriginState,
    prop: Proposal,
    live_head: String,
    local: crate::changes::LocalChanges,
    title: Option<&str>,
    description: Description<'_>,
    author_login: Option<&str>,
) -> Result<ProposeOutcome, RemoteError> {
    let collected = collect_changes(
        provider,
        spec,
        domain_root,
        state_dir,
        &local,
        description.text,
    )
    .await?;

    let (added, updated, deleted, indexes) = count_collected(&collected);
    let generated_title = generate_title(added, updated, deleted, indexes, domain_name);
    let effective_title = title.map(str::to_string).unwrap_or(generated_title);
    let summary = generate_summary_line(added, updated, deleted, indexes);
    let body = description.body(|| generate_body(&summary, &collected.entries, domain_name));

    // Parents: plain child of the branch head while the proposal's recorded
    // base still equals the current one; a two-parent merge commit (head
    // first, then the advanced base) once the base moved, so the PR's merge
    // base moves forward and the diff never shows upstream changes as ours.
    let parents: Vec<String> = if prop.base_commit.as_deref() == Some(state.base_commit.as_str()) {
        vec![live_head.clone()]
    } else {
        vec![live_head.clone(), state.base_commit.clone()]
    };

    let tree_sha = provider
        .create_tree(spec, &state.base_commit, &collected.writes)
        .await?;
    crate::progress::committing();
    let commit_sha = provider
        .create_commit(spec, &effective_title, &tree_sha, &parents)
        .await?;
    // Announce the push before making it. Everything from here to the final
    // save is one logical step that the network, or a dying process, can cut
    // in half; the only half that leaves a mark upstream is a landed
    // `update_branch`, and a landed branch move whose `head_commit` never
    // caught up reads exactly like a reviewer's amendment. Recording the sha
    // first turns that into a recognizable "our own interrupted update"
    // (see `Proposal::pending_head_commit` and `head_is_ours`), which the next
    // share adopts. Saving twice costs one small file write per update.
    {
        let record = state
            .proposals
            .iter_mut()
            .find(|p| p.number == prop.number)
            .expect("the open proposal was just read out of this state");
        record.pending_head_commit = Some(commit_sha.clone());
    }
    state.save(state_dir)?;

    provider
        .update_branch(spec, &prop.branch, &commit_sha, false)
        .await?;
    provider
        .update_proposal(spec, prop.number, title, Some(&body), None)
        .await?;

    let record = state
        .proposals
        .iter_mut()
        .find(|p| p.number == prop.number)
        .expect("the open proposal was just read out of this state");
    record.files = collected.files;
    record.head_commit = Some(commit_sha);
    // The push is finished and recorded: nothing is pending any more.
    record.pending_head_commit = None;
    record.base_commit = Some(state.base_commit.clone());
    record.updated_at = Some(time::now());
    if let Some(t) = title {
        record.title = t.to_string();
    }
    // Whoever opened the proposal stays its author: on GitHub it is still theirs,
    // whoever pushed last. The new commit names who made it. A record with no
    // author yet takes this one.
    if record.author_login.is_none() {
        record.author_login = author_login.map(str::to_string);
    }
    state.save(state_dir)?;

    Ok(ProposeOutcome::Updated(ProposeReport {
        url: prop.url,
        number: prop.number,
        branch: prop.branch,
        added: collected.added,
        updated: collected.updated,
        deleted: collected.deleted,
        skipped_large: local.skipped_large,
        summary,
        // The living-proposal path is the fallback: no chain, no position.
        stack_number: None,
        stack_position: None,
    }))
}

/// Stacks a new layer on top of the open chain: a commit whose single parent
/// is the top layer's head, a branch of its own and a pull request targeting
/// the top layer's branch, then linked into the forge's stack.
///
/// The tree is built on `top_head` rather than on the trunk, so the layer
/// carries everything the layers below it carry and the forge's diff shows
/// only what this share adds. The commit has exactly one parent for the same
/// reason: a merge commit would drag the trunk into a layer that is meant to
/// read as one reviewable step.
///
/// Linkage comes last and is allowed to fail. The pull request already
/// exists by then, so a failed `create_stack`/`extend_stack` leaves the chain
/// degraded (every layer open, none of them grouped) rather than losing the
/// share: [`crate::state::OriginState::stack_link_pending`] records the debt
/// and [`retry_stack_link`] pays it off at the start of the next operation.
///
/// One failure is not a debt but a mismatch, and retrying it would wedge the
/// chain forever: an extend the forge refuses because the recorded stack is
/// no longer the open chain ([`stack_no_longer_matches`] - a member closed
/// out from under it, or the stack dissolved on the website). That one is
/// settled here and now, by rebuilding the stack over the open chain with
/// this layer in it ([`rebuild_stack`]).
#[allow(clippy::too_many_arguments)]
async fn stack_new_layer(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    mut state: OriginState,
    top: Proposal,
    top_head: String,
    local: crate::changes::LocalChanges,
    title: Option<&str>,
    description: Description<'_>,
    author_login: Option<&str>,
) -> Result<ProposeOutcome, RemoteError> {
    let collected = collect_changes(
        provider,
        spec,
        domain_root,
        state_dir,
        &local,
        description.text,
    )
    .await?;

    let (added, updated, deleted, indexes) = count_collected(&collected);
    let generated_title = generate_title(added, updated, deleted, indexes, domain_name);
    let effective_title = title.map(str::to_string).unwrap_or(generated_title);
    let summary = generate_summary_line(added, updated, deleted, indexes);
    let body = description.body(|| generate_body(&summary, &collected.entries, domain_name));

    let tree_sha = provider
        .create_tree(spec, &top_head, &collected.writes)
        .await?;
    crate::progress::committing();
    let commit_sha = provider
        .create_commit(
            spec,
            &effective_title,
            &tree_sha,
            std::slice::from_ref(&top_head),
        )
        .await?;
    let branch = share_branch_name(domain_name);
    provider.create_branch(spec, &branch, &commit_sha).await?;
    let handle = provider
        .create_proposal(
            spec,
            &ProposalRequest {
                title: effective_title.clone(),
                body,
                branch: branch.clone(),
                base_branch: top.branch.clone(),
            },
        )
        .await?;

    // The record joins the chain before the linkage is attempted, so the
    // rebuild below has the whole open chain - this layer included - to
    // recreate the stack over.
    state.proposals.push(Proposal {
        number: handle.number,
        url: handle.url.clone(),
        branch: branch.clone(),
        title: effective_title,
        created_at: time::now(),
        status: ProposalStatus::Open,
        files: collected.files,
        head_commit: Some(commit_sha),
        pending_head_commit: None,
        // A layer's base is the layer below it, never the trunk.
        base_commit: Some(top_head),
        review_state: None,
        feedback: Vec::new(),
        updated_at: None,
        author_login: author_login.map(str::to_string),
    });

    // With no stack number yet the chain is exactly the layer below plus this
    // one: `chain_is_stacked` only lets an unlinked chain here while a single
    // layer is open, so those two are the whole stack.
    let open: Vec<u64> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .map(|p| p.number)
        .collect();
    let linked = match state.stack_number {
        None => provider
            .create_stack(spec, &[top.number, handle.number])
            .await
            .map(|info| info.number),
        Some(number) => match provider.extend_stack(spec, number, &[handle.number]).await {
            Ok(_) => Ok(number),
            // The stack this machine records is no longer the open chain -
            // a member settled out from under it, or somebody dissolved it -
            // and every later extend would be refused the same way. Rebuild
            // it once rather than wedging the chain forever. One 404 arrives
            // here wearing the same clothes and is not that at all: a
            // repository deleted or made invisible answers every stack path
            // the same way, so the rebuild fails too and the chain simply
            // records `stack_link_pending` instead of reporting the missing
            // repository - the proposals all exist and the next operation
            // against the repository is what names the real problem.
            Err(e) if stack_no_longer_matches(&e) => {
                rebuild_stack(provider, spec, number, &open).await
            }
            Err(e) => Err(e),
        },
    };
    match linked {
        Ok(number) => {
            state.stack_number = Some(number);
            state.stack_link_pending = false;
        }
        Err(e) => {
            tracing::debug!(
                "linking proposal #{} into the stack failed; the chain is degraded until the next share: {e}",
                handle.number
            );
            state.stack_link_pending = true;
        }
    }
    state.save(state_dir)?;

    Ok(ProposeOutcome::Proposed(ProposeReport {
        url: handle.url,
        number: handle.number,
        branch,
        added: collected.added,
        updated: collected.updated,
        deleted: collected.deleted,
        skipped_large: local.skipped_large,
        summary,
        stack_number: state.stack_number,
        stack_position: Some(open_position(&state, handle.number)),
    }))
}

/// Where the proposal numbered `number` sits among the open layers, as
/// `(1-based position, open layers)`. A number that is not open reads as the
/// top, which is what a freshly pushed layer is anyway.
fn open_position(state: &OriginState, number: u64) -> (usize, usize) {
    let open: Vec<u64> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .map(|p| p.number)
        .collect();
    let position = open
        .iter()
        .position(|n| *n == number)
        .map(|i| i + 1)
        .unwrap_or(open.len());
    (position, open.len())
}

/// The index into `state.proposals` of the layer a share named to amend, or
/// the teaching refusal listing what is actually open.
///
/// Two rules, one message. The number must name an OPEN record, and off the
/// stacked path it must name the only one: the fallback flow has a single
/// living proposal by construction, and a chain of records left over from
/// before stacking is exactly the state where naming one of them would mean
/// something this machine cannot deliver.
fn amend_target_index(
    state: &OriginState,
    number: u64,
    stacked_path: bool,
) -> Result<usize, RemoteError> {
    let open: Vec<(usize, &Proposal)> = state
        .proposals
        .iter()
        .enumerate()
        .filter(|(_, p)| p.status == ProposalStatus::Open)
        .collect();
    let stacked = stacked_path && chain_is_stacked(state);
    match open.iter().find(|(_, p)| p.number == number) {
        Some((index, _)) if stacked || open.len() == 1 => Ok(*index),
        _ => Err(not_an_open_layer(state, number)),
    }
}

/// The refusal a share naming an unamendable proposal gets: what it named and
/// what is open instead, each layer with its position in the chain, so the
/// caller can retry against a real number without a second call.
fn not_an_open_layer(state: &OriginState, number: u64) -> RemoteError {
    let open: Vec<String> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .enumerate()
        .map(|(position, p)| format!("#{} (layer {})", p.number, position + 1))
        .collect();
    if open.is_empty() {
        return RemoteError::Refused(format!(
            "proposal #{number} is not an open layer of this domain; this domain has no open layers"
        ));
    }
    RemoteError::Refused(format!(
        "proposal #{number} is not an open layer of this domain; open layers: {}",
        open.join(", ")
    ))
}

/// The refusal a share naming a layer whose branch is gone upstream earns:
/// there is no branch left to amend, and re-creating one behind the same
/// pull request would be a different operation than the caller asked for.
fn branch_gone(layer: &Proposal) -> RemoteError {
    RemoteError::Refused(format!(
        "proposal #{}'s branch {} is gone upstream; withdraw the proposal and share again",
        layer.number, layer.branch
    ))
}

/// The refusal a layer that cannot be replayed earns, named rather than
/// worked around: rebuilding a layer's tree needs the blob shas its record
/// carries, and a record written before those existed (pre-0.17.0) has none.
fn unreplayable_layer(number: u64) -> RemoteError {
    RemoteError::Refused(format!(
        "layer #{number} predates stacked shares and cannot be replayed; withdraw it or merge it first"
    ))
}

/// Checks every open layer from `from_index` up for the blob shas a replay
/// needs, so an amend or a repair refuses BEFORE its first write rather than
/// halfway up the chain. A deletion needs no blob and is never the reason.
fn ensure_replayable(state: &OriginState, from_index: usize) -> Result<(), RemoteError> {
    for layer in state
        .proposals
        .iter()
        .skip(from_index)
        .filter(|p| p.status == ProposalStatus::Open)
    {
        let missing = layer.files.iter().any(|file| {
            matches!(
                file.change,
                ProposedChange::Added | ProposedChange::Modified
            ) && file.blob_sha.is_none()
        });
        if missing {
            return Err(unreplayable_layer(layer.number));
        }
    }
    Ok(())
}

/// The refusal a cascade earns when a layer it would replay is carrying
/// commits this machine did not make.
///
/// A replay force-updates a branch, so running it over a reviewer's work
/// would destroy that work with nothing to recover it from. The whole
/// operation stops instead, naming the layer that is holding it up and the
/// two ways forward: take the commits in, or leave that layer alone until its
/// review is done.
fn upper_layer_diverged(layer: &Proposal) -> RemoteError {
    RemoteError::Refused(format!(
        "proposal #{} carries commits this machine did not make, and re-basing the chain would overwrite them; pull this domain to take in what was pushed onto {}, or let that layer's review finish before changing the chain below it",
        layer.number, layer.branch
    ))
}

/// The upfront pass every cascade makes before its first write: each open
/// layer from `from_index` up has to be replayable from its own record
/// ([`ensure_replayable`]) AND still standing where this machine left it.
///
/// The second half is the safety rule that gives the cascade the protection
/// every other write path here already has. A replay is a forced ref move, so
/// a reviewer's commits on a layer ABOVE the one being changed would be
/// obliterated by an amend or a repair that never looked at them. So every
/// layer the cascade would replay is probed with `branch_ref` first, and a
/// live head that is neither the recorded head nor a half-finished push of
/// this machine's ([`head_is_ours`]) stops the WHOLE operation - not that one
/// layer, the operation - before anything at all is written. Which is why
/// this is one pass and one call site per operation rather than a check
/// inside [`cascade_replays`]: a refusal halfway up would leave a chain worse
/// than it found it.
///
/// The diverged layer is RETURNED rather than raised, because the two callers
/// owe their callers different answers for it: a share reports
/// [`ProposeOutcome::ProposalDiverged`] naming that layer, a repair raises
/// [`upper_layer_diverged`].
///
/// A branch that is simply gone is neither replayable-nor-ours nor a
/// divergence, and is not refused here: the settle paths a share and a repair
/// already carry are what speak for those.
async fn ensure_cascade_ready(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &OriginState,
    from_index: usize,
) -> Result<Option<Proposal>, RemoteError> {
    ensure_replayable(state, from_index)?;
    for layer in state
        .proposals
        .iter()
        .skip(from_index)
        .filter(|p| p.status == ProposalStatus::Open)
    {
        if let Some(live_head) = provider.branch_ref(spec, &layer.branch).await?
            && !head_is_ours(layer, &live_head)
        {
            return Ok(Some(layer.clone()));
        }
    }
    Ok(None)
}

/// The lowest OPEN layer standing on a commit that is no longer the head of
/// the layer below it, together with the head it should be standing on.
///
/// This is what a cascade that died half-way leaves behind, and it is a
/// different shape from a hole: nothing left the chain, every member is still
/// a member, and one branch simply never made it onto its new parent. The
/// repair it needs is therefore only a re-base - dissolving and recreating an
/// intact membership would churn the stack number for nothing.
///
/// The bottom layer is deliberately not measured against the trunk here. An
/// advanced trunk under an intact chain is ordinary (an amend re-bases a
/// layer onto it; a repair does not), and [`stack_shape_broken`] only reads
/// that comparison where a hole opened beneath the bottom survivor - which is
/// the other repair's business.
fn first_misaligned_layer(state: &OriginState) -> Option<(usize, String)> {
    let mut below: Option<&Proposal> = None;
    for (index, prop) in state.proposals.iter().enumerate() {
        if prop.status != ProposalStatus::Open {
            continue;
        }
        if let Some(layer) = below {
            // A layer below with no recorded head says nothing about where the
            // one above it belongs, so there is no re-base to plan for THIS
            // pair - and only for this pair. Abandoning the whole walk on one
            // such layer would let a record written before head commits
            // existed, or one an interrupted push left blank, silence the scan
            // for every pair above it too, and the chain would sit wedged on a
            // misalignment nothing was looking for any more.
            match layer.head_commit.as_deref() {
                Some(parent) if prop.base_commit.as_deref() != Some(parent) => {
                    return Some((index, parent.to_string()));
                }
                _ => {}
            }
        }
        below = Some(prop);
    }
    None
}

/// The chain tip BELOW the layer at `index`: the trunk snapshot with every
/// open layer beneath it laid over ([`tip_files_over`]), which is both what
/// that layer's own delta is measured against and the presence walk a replay
/// asks before writing a deletion - retiring a path nothing below carries is
/// not a change, it is noise in someone's review.
fn tip_below_layer(state: &OriginState, index: usize) -> BTreeMap<String, BaseStamp> {
    let below: Vec<&Proposal> = state.proposals[..index]
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .collect();
    tip_files_over(&state.files, &below)
}

/// Amends the open layer at `index`: a fresh commit on ITS branch carrying
/// its own delta again, then [`cascade_replays`] over every layer above it.
///
/// What the layer proposes afterwards is its recorded files with this share's
/// work merged in, recomputed against the tip below it: a path this share
/// touched takes the working tree's content, and a path it did not keeps
/// exactly what the record carries, blob sha and digest included. The working
/// tree cannot speak for the latter - it holds the chain TIP, so a file a
/// layer above changed reads there as that layer's content, not this one's -
/// and re-reading it would quietly move one layer's work into another's. A
/// fresh change is dropped from the layer when its content already matches
/// the tip below (there is nothing left to propose there) and a retirement is
/// dropped when nothing below carries the path; a KEPT entry is not re-tested
/// that way, since its own recorded content is what defines the layer.
///
/// One consequence to know before reaching for this verb: a fresh edit to a
/// path an open layer ABOVE owns lands in the amended layer's commit, and
/// then that layer's replay writes its own recorded content over it, so at
/// the chain tip the edit is gone and the file reads as an unshared local
/// change again on the next share. Nothing is lost on disk and no layer is
/// corrupted, but the edit is not where the caller meant it to be. Amending
/// the layer that OWNS the path is the way to change it.
///
/// Three properties the shape of this function exists for:
///
/// - the commit's parent is ALWAYS the layer's live head alone. A stacked
///   layer is one reviewable step, and a merge commit would drag the trunk
///   into it; an advanced trunk arrives through the tree instead, since the
///   tree is built on the tip below rather than on the layer's own history.
/// - divergence is checked on every layer this touches, this one and each one
///   above it, and all of it before the first write. The layers above are
///   rewritten from their records by a forced ref move, so a reviewer's
///   commits sitting on one of them refuse the whole amend
///   ([`ensure_cascade_ready`]) rather than being silently replaced.
/// - not one stack call is made. No base ref moves, so the forge's membership
///   holds exactly as it stands.
///
/// **The tail of this signature is full.** `title`, `description`,
/// `author_login` and `files` are four adjacent `Option`s, three of them
/// `Option<&str>`, and at four a caller can swap two of them and still
/// compile. They are passed as plain values rather than through
/// [`ShareOptions`] on purpose - this function is identity-unaware and takes
/// what it is given - but that reason does not stretch to a fifth. Whoever
/// needs to pass one more thing restructures instead: a small parameter struct
/// for the amend, or the fields moved onto one the caller already builds.
#[allow(clippy::too_many_arguments)]
async fn amend_layer(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    domain_name: &str,
    state_dir: &Path,
    mut state: OriginState,
    index: usize,
    title: Option<&str>,
    description: Description<'_>,
    author_login: Option<&str>,
    // Only `files` and `reflection` are read: what the share carries and the
    // Reflection mode its detection runs under.
    options: ShareOptions<'_>,
) -> Result<ProposeOutcome, RemoteError> {
    let files = options.files;
    // Nothing is written until every layer this cascade replays is known to be
    // replayable AND known to be ours: a chain re-based halfway is worse than
    // one never touched, and a reviewer's commits above are not this share's
    // to overwrite. The amended layer itself is not in that set - it is
    // rebuilt from the working tree rather than replayed from its record, so
    // [`collect_amend_changes`] decides per file what it can stand on, and
    // its own divergence is checked just below.
    if let Some(above) = ensure_cascade_ready(provider, spec, &state, index + 1).await? {
        return Ok(ProposeOutcome::ProposalDiverged {
            number: above.number,
            url: above.url,
            branch: above.branch,
        });
    }

    let layer = state.proposals[index].clone();
    let live_head = match provider.branch_ref(spec, &layer.branch).await? {
        Some(live_head) => {
            if !head_is_ours(&layer, &live_head) {
                // A reviewer moved the very layer this share would amend;
                // refuse before any write, exactly as a stacking share does.
                return Ok(ProposeOutcome::ProposalDiverged {
                    number: layer.number,
                    url: layer.url,
                    branch: layer.branch,
                });
            }
            live_head
        }
        // The branch is gone. A stacking share settles such a layer and
        // carries on, but this share named it: there is nothing to amend.
        None => return Err(branch_gone(&layer)),
    };

    // This share's own work is what stands against the chain tip; the layer's
    // recorded files are already proposed and are not it.
    let fresh = select_share_files(
        local_changes_off_runtime(
            domain_root,
            effective_tip_files(&state),
            state_dir,
            options.reflection,
            Digests::Exact,
        )
        .await?,
        files,
    )?;
    if fresh.changes.is_empty() {
        // An earlier share into this layer that never recorded its push
        // (`pending_head_commit`) is settled here rather than left behind,
        // since a discard refuses the layer's paths while it stands:
        //
        // - the push never landed (the live head is the recorded one): the
        //   record is still the truth, so the pending sha is dropped;
        // - the push landed: the branch carries content the record does not
        //   name, and the commit's files are not known here, so adopting the
        //   head as it stands would make the record lie. The layer is rebuilt
        //   from its record instead (nothing fresh, so every entry is kept)
        //   and pushed fast-forward on top of it, which makes the branch
        //   carry what the record and the working tree say again.
        match layer.pending_head_commit.as_deref() {
            Some(pending) if pending == live_head => {}
            Some(_) => {
                state.proposals[index].pending_head_commit = None;
                state.save(state_dir)?;
                return Ok(ProposeOutcome::NothingToShare {
                    skipped_large: fresh.skipped_large,
                });
            }
            None => {
                return Ok(ProposeOutcome::NothingToShare {
                    skipped_large: fresh.skipped_large,
                });
            }
        }
    }

    // Which paths the layers above claim decides whether the working tree may
    // be read for a file this layer's record can no longer name a blob for:
    // where a layer above owns the path, the tree holds that layer's content.
    let owned_above: BTreeSet<String> = state.proposals[index + 1..]
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .flat_map(|p| p.files.iter().map(|file| file.path.clone()))
        .collect();

    let below = tip_below_layer(&state, index);
    let collected = collect_amend_changes(
        provider,
        spec,
        domain_root,
        state_dir,
        &layer,
        &below,
        &owned_above,
        &fresh,
        description.text,
    )
    .await?;

    let (added, updated, deleted, indexes) = count_collected(&collected);
    let generated_title = generate_title(added, updated, deleted, indexes, domain_name);
    let effective_title = title.map(str::to_string).unwrap_or(generated_title);
    let summary = generate_summary_line(added, updated, deleted, indexes);
    let body = description.body(|| generate_body(&summary, &collected.entries, domain_name));

    // The tree is built on the tip below this layer - the layer beneath it,
    // or the trunk for the bottom one - so the layer's diff stays its own
    // delta and an advanced trunk costs no merge commit.
    let below_head = state.proposals[..index]
        .iter()
        .rev()
        .find(|p| p.status == ProposalStatus::Open)
        .and_then(|p| p.head_commit.clone())
        .unwrap_or_else(|| state.base_commit.clone());

    let tree_sha = provider
        .create_tree(spec, &below_head, &collected.writes)
        .await?;
    crate::progress::committing();
    let commit_sha = provider
        .create_commit(
            spec,
            &effective_title,
            &tree_sha,
            std::slice::from_ref(&live_head),
        )
        .await?;

    // The push is announced before it is made, the same interrupted-update
    // protocol an ordinary share update follows (see `pending_head_commit`
    // and `head_is_ours`), and the branch moves fast-forward: this layer's
    // own history is being extended, not rewritten.
    state.proposals[index].pending_head_commit = Some(commit_sha.clone());
    state.save(state_dir)?;

    provider
        .update_branch(spec, &layer.branch, &commit_sha, false)
        .await?;
    provider
        .update_proposal(spec, layer.number, title, Some(&body), None)
        .await?;

    {
        let record = &mut state.proposals[index];
        record.files = collected.files;
        record.head_commit = Some(commit_sha.clone());
        record.pending_head_commit = None;
        record.base_commit = Some(below_head);
        record.updated_at = Some(time::now());
        if let Some(t) = title {
            record.title = t.to_string();
        }
        // The layer stays its author's, as a proposal an update reaches does:
        // the amender's commit names who made it. A record with no author yet
        // takes this one.
        if record.author_login.is_none() {
            record.author_login = author_login.map(str::to_string);
        }
    }
    state.save(state_dir)?;

    // Every layer above now sits on a commit that is no longer this layer's
    // head, so each is replayed onto the amended one, bottom-up.
    cascade_replays(provider, spec, &mut state, state_dir, index + 1, commit_sha).await?;

    Ok(ProposeOutcome::Updated(ProposeReport {
        url: layer.url,
        number: layer.number,
        branch: layer.branch,
        added: collected.added,
        updated: collected.updated,
        deleted: collected.deleted,
        skipped_large: fresh.skipped_large,
        summary,
        stack_number: state.stack_number,
        stack_position: Some(open_position(&state, layer.number)),
    }))
}

/// Collects what an amended layer proposes: its recorded files with `fresh`
/// merged in, every entry recomputed against `below` (the tip beneath the
/// layer), and the content of each path this share touched sent again
/// (text inline, anything else as a blob upload).
///
/// A recorded entry is kept verbatim - its blob sha is what rebuilds the
/// tree - unless this share speaks for the same path or the entry stopped
/// being a change against `below`. A fresh change whose content already
/// matches `below` takes the path OUT of the layer entirely: the layer has
/// nothing left to propose there.
///
/// A kept entry from before blob shas were recorded (pre-0.17.0) has nothing
/// to rebuild the tree from, and there is exactly one place to get it back:
/// the working tree. That is sound only where no OPEN layer above owns the
/// path, since above it the tree holds the upper layer's content rather than
/// this one's - `owned_above` is that set, and a path in it refuses the whole
/// amend with the teaching error instead. Where the re-read is allowed it is
/// still checked rather than trusted: a kept entry is by construction one
/// that did not change against the chain tip, so the bytes on disk must hash
/// to the digest the record carries, and content that does not is a refusal
/// rather than a blob upload of the wrong bytes.
#[allow(clippy::too_many_arguments)]
async fn collect_amend_changes(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    layer: &Proposal,
    below: &BTreeMap<String, BaseStamp>,
    owned_above: &BTreeSet<String>,
    fresh: &crate::changes::LocalChanges,
    description: Option<&str>,
) -> Result<CollectedChanges, RemoteError> {
    let sub = spec.subpath.as_deref();
    let fresh_paths: BTreeSet<&str> = fresh.changes.iter().map(LocalChange::path).collect();

    let mut merged: BTreeMap<String, ProposedFile> = BTreeMap::new();
    // Every kept entry is judged before a single blob goes up. A refusal on
    // the third entry used to land after the first two had already been
    // uploaded, leaving orphan blobs behind on a share that refused, so the
    // re-read and its checks run as a pre-pass and the uploads follow only
    // once the whole set has passed.
    let mut rebuild: Vec<(String, Vec<u8>)> = Vec::new();
    for file in &layer.files {
        if fresh_paths.contains(file.path.as_str()) {
            continue;
        }
        let still_a_change = match file.change {
            ProposedChange::Added | ProposedChange::Modified => true,
            ProposedChange::Deleted => below.contains_key(&file.path),
        };
        if !still_a_change {
            continue;
        }
        let kept = file.clone();
        let needs_blob = matches!(
            kept.change,
            ProposedChange::Added | ProposedChange::Modified
        ) && kept.blob_sha.is_none();
        if needs_blob {
            if owned_above.contains(&kept.path) {
                return Err(unreplayable_layer(layer.number));
            }
            let Some(recorded) = kept.sha256.clone() else {
                // No blob and no digest: nothing to rebuild the file from and
                // nothing to check a re-read against.
                return Err(unreplayable_layer(layer.number));
            };
            let wt_path =
                checked_working_path(state_dir, domain_root, fresh.disk_path(&kept.path))?;
            let Some(bytes) = read_optional_file(&wt_path)? else {
                return Err(unreplayable_layer(layer.number));
            };
            if state::sha256_hex(&bytes) != recorded {
                return Err(RemoteError::Refused(format!(
                    "layer #{} records {} at content the working tree no longer holds; share that change or withdraw the layer",
                    layer.number, kept.path
                )));
            }
            rebuild.push((kept.path.clone(), bytes));
        }
        merged.insert(kept.path.clone(), kept);
    }
    // What this share sends for the paths it reads, rebuilt or fresh. Text
    // goes inline, so GitHub has no blob for it yet and the tree must carry
    // the text itself; a kept entry this share does not touch names the
    // blob GitHub already holds.
    let mut sent: BTreeMap<String, TreeContent> = BTreeMap::new();
    for (path, bytes) in rebuild {
        keep_proposed_copy(state_dir, &path, &bytes);
        let write = tree_content(provider, spec, &bytes).await?;
        // Every rebuilt path was inserted into `merged` by the pass above, in
        // the same iteration that queued it here, and nothing removes from
        // `merged` in between: a miss would mean the two passes disagree.
        let entry = merged
            .get_mut(&path)
            .expect("a rebuilt path is one the pre-pass kept");
        entry.blob_sha = write.blob_sha().map(str::to_string);
        entry.size = Some(bytes.len() as u64);
        sent.insert(path, write);
    }

    for change in &fresh.changes {
        match change {
            LocalChange::Added { path, .. } | LocalChange::Modified { path, .. } => {
                // Read first, and judge and record the bytes that are read,
                // never the digest the detection saw: a write in between
                // would otherwise leave a record naming content the layer
                // does not carry.
                let wt_path = checked_working_path(state_dir, domain_root, fresh.disk_path(path))?;
                let bytes = read_working_file(&wt_path)?;
                let sha256 = state::sha256_hex(&bytes);
                let beneath = below.get(path);
                if beneath.map(|stamp| stamp.sha256.as_str()) == Some(sha256.as_str()) {
                    // The tip below already carries exactly this content.
                    merged.remove(path);
                    sent.remove(path);
                    continue;
                }
                keep_proposed_copy(state_dir, path, &bytes);
                let write = tree_content(provider, spec, &bytes).await?;
                let blob_sha = write.blob_sha().map(str::to_string);
                sent.insert(path.clone(), write);
                merged.insert(
                    path.clone(),
                    ProposedFile {
                        path: path.clone(),
                        change: match beneath {
                            Some(_) => ProposedChange::Modified,
                            None => ProposedChange::Added,
                        },
                        sha256: Some(sha256),
                        blob_sha,
                        size: Some(bytes.len() as u64),
                    },
                );
            }
            LocalChange::Deleted { path } => {
                if !below.contains_key(path) {
                    // Nothing below carries it, so there is nothing here to
                    // retire: the layer simply stops proposing the path.
                    merged.remove(path);
                    continue;
                }
                merged.insert(
                    path.clone(),
                    ProposedFile {
                        path: path.clone(),
                        change: ProposedChange::Deleted,
                        sha256: None,
                        blob_sha: None,
                        size: None,
                    },
                );
            }
        }
    }

    let mut out = CollectedChanges {
        writes: Vec::new(),
        files: Vec::new(),
        added: Vec::new(),
        updated: Vec::new(),
        deleted: Vec::new(),
        entries: ChangeEntries::default(),
    };
    for (path, file) in merged {
        match file.change {
            ProposedChange::Added | ProposedChange::Modified => {
                let write = match sent.remove(&path) {
                    Some(write) => write,
                    None => TreeContent::Blob {
                        blob_sha: file
                            .blob_sha
                            .clone()
                            .ok_or_else(|| unreplayable_layer(layer.number))?,
                    },
                };
                out.writes.push(TreeWrite {
                    path: to_repo_relative(&path, sub),
                    write,
                });
                // Content is only worth reading back for the generated body's
                // engram titles, and a kept entry's file may not be on disk at
                // all (a layer above may have retired it since); an unreadable
                // one simply falls back to its bare path.
                if description.is_none() {
                    let wt_path =
                        checked_working_path(state_dir, domain_root, fresh.disk_path(&path))?;
                    let content = read_optional_file(&wt_path)?.unwrap_or_default();
                    match file.change {
                        ProposedChange::Added => out.entries.added.push((path.clone(), content)),
                        _ => out.entries.updated.push((path.clone(), content)),
                    }
                }
                match file.change {
                    ProposedChange::Added => out.added.push(path.clone()),
                    _ => out.updated.push(path.clone()),
                }
            }
            ProposedChange::Deleted => {
                out.writes.push(TreeWrite {
                    path: to_repo_relative(&path, sub),
                    write: TreeContent::Delete,
                });
                if description.is_none() {
                    let base_content = state::read_base_file(state_dir, &path)?;
                    out.entries.deleted.push((path.clone(), base_content));
                }
                out.deleted.push(path.clone());
            }
        }
        out.files.push(file);
    }

    Ok(out)
}

/// Replays every open layer from `from_index` up onto `parent_head`,
/// bottom-up, rebuilding each one's commit from its OWN recorded files and
/// forcing its branch onto the result.
///
/// This is what makes a mid-chain change self-healing: an amend below (and, in
/// the withdrawal repair, a hole cut out of the chain) leaves every layer
/// above sitting on a commit that is no longer the chain, and each one is put
/// back where it belongs without a human re-basing anything. A layer's content
/// comes from its record rather than from the working tree, which holds the
/// chain tip and could not tell one layer's work from another's.
///
/// It never touches a replayed layer's [`Proposal::author_login`], and that is
/// the rule rather than an omission: a replay re-parents somebody else's
/// proposal, it does not propose it, so a chain amended by a fourth person
/// still names the three who shared its layers.
///
/// The heads of the layers it replays ARE its precondition, and one it does
/// not check itself: [`ensure_cascade_ready`] probes every one of them in the
/// caller's single upfront pass, so that a layer carrying a reviewer's
/// commits refuses the whole operation before any write rather than being
/// force-updated away halfway up. Calling this without that pass would
/// overwrite work nothing can recover.
///
/// Two rules the replay follows. A deletion is written only when the path is
/// actually present in the tip below that layer ([`tip_below_layer`]), so a
/// retirement of something no longer there is dropped rather than replayed as
/// a phantom change. And each layer's branch move follows the same
/// interrupted-update protocol a share update does - the sha recorded and
/// saved BEFORE the ref moves, promoted and cleared after - except the move is
/// forced: a replayed layer's history is rewritten, not extended.
async fn cascade_replays(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
    state_dir: &Path,
    from_index: usize,
    mut parent_head: String,
) -> Result<(), RemoteError> {
    let sub = spec.subpath.as_deref();
    for index in from_index..state.proposals.len() {
        if state.proposals[index].status != ProposalStatus::Open {
            continue;
        }
        let layer = state.proposals[index].clone();
        let below = tip_below_layer(state, index);

        let mut writes = Vec::new();
        for file in &layer.files {
            match file.change {
                ProposedChange::Added | ProposedChange::Modified => {
                    // Guarded before the first write by `ensure_replayable`;
                    // refusing here too costs nothing and beats a panic on a
                    // caller that skipped the check.
                    let blob_sha = file
                        .blob_sha
                        .clone()
                        .ok_or_else(|| unreplayable_layer(layer.number))?;
                    writes.push(TreeWrite {
                        path: to_repo_relative(&file.path, sub),
                        write: TreeContent::Blob { blob_sha },
                    });
                }
                ProposedChange::Deleted => {
                    if below.contains_key(&file.path) {
                        writes.push(TreeWrite {
                            path: to_repo_relative(&file.path, sub),
                            write: TreeContent::Delete,
                        });
                    }
                }
            }
        }

        let tree_sha = provider.create_tree(spec, &parent_head, &writes).await?;
        let commit_sha = provider
            .create_commit(
                spec,
                &layer.title,
                &tree_sha,
                std::slice::from_ref(&parent_head),
            )
            .await?;

        state.proposals[index].pending_head_commit = Some(commit_sha.clone());
        state.save(state_dir)?;

        provider
            .update_branch(spec, &layer.branch, &commit_sha, true)
            .await?;

        {
            let record = &mut state.proposals[index];
            record.head_commit = Some(commit_sha.clone());
            record.pending_head_commit = None;
            record.base_commit = Some(parent_head);
            record.updated_at = Some(time::now());
        }
        state.save(state_dir)?;

        parent_head = commit_sha;
    }
    Ok(())
}

/// What a chain repair did, carried back to the caller's report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct RepairOutcome {
    /// Whether the repair touched the forge at all (a dissolve, a replay or a
    /// recreate).
    repaired: bool,
    /// The NEW stack number a recreate allocated, when one ran.
    restacked: Option<u64>,
}

/// Whether the recorded chain and the stack this machine believes in have
/// come apart, without asking the forge anything.
///
/// Three shapes say so. Two are the residue of a layer leaving the chain
/// outside a withdrawal - a settled gone branch ref, or a reviewer closing one
/// layer of several - and a stack whose members are no longer a chain wedges
/// every later `extend_stack` with the base-ref 422 and cannot be unwedged
/// without dissolving first, so finding those cheaply matters. The third is a
/// re-base that never finished, which needs no stack call at all:
///
/// - a stack number with fewer than two open layers under it, which is a
///   number naming something that is not a chain any more;
/// - an open layer whose recorded base is not the head of the open layer below
///   it: a hole in between the two, or - where nothing left the chain at all -
///   a cascade that died half-way and left that branch behind
///   ([`first_misaligned_layer`], which is what [`repair_chain`] tells the two
///   apart with);
/// - a hole below the bottom open layer, which shows as that layer not yet
///   standing on the trunk it now has to target.
///
/// Every test is a comparison of recorded fields, so this costs no call, and
/// each one reads false again once [`repair_chain`] has done its work - a
/// repaired chain must not re-repair itself on every later operation.
///
/// A chain carrying a merged layer with open work above it answers false
/// whatever its shape: such a chain is not repairable at all until the merge
/// is pulled in ([`merged_layer_blocking_repair`]), so the honest answer is
/// "not for this function to fix" rather than "fine".
fn stack_shape_broken(state: &OriginState) -> bool {
    if state.stack_number.is_none() {
        return false;
    }
    if merged_layer_blocking_repair(state).is_some() {
        return false;
    }
    let open: Vec<&Proposal> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .collect();
    let Some(bottom) = open.first() else {
        return true;
    };
    if open.len() < 2 {
        return true;
    }
    // A hole under the bottom survivor: only a repair puts that layer onto the
    // trunk, so a recorded base still naming the vanished layer's head says
    // the repair has not run. The trunk moving on under an intact chain is not
    // this shape - there is no hole beneath the bottom layer then.
    let hole_below = state
        .proposals
        .iter()
        .take_while(|p| p.number != bottom.number)
        .any(|p| p.status != ProposalStatus::Open);
    if hole_below && bottom.base_commit.as_deref() != Some(state.base_commit.as_str()) {
        return true;
    }
    open.windows(2)
        .any(|pair| pair[1].base_commit != pair[0].head_commit)
}

/// The merged layer that makes this chain unrepairable, if it carries one.
///
/// A repair rebuilds every layer above a hole from the layers below it, and a
/// merged layer's content is in neither place yet: it lives on the trunk, and
/// only the next [`pull`] advances `base_commit` and the base snapshot onto
/// it. Replaying over that would rebuild the survivors WITHOUT the merged
/// files, which on the forge reads as those files being deleted - a corrupt
/// review rather than a repaired chain. The way out is the pull that consumes
/// it, which both arms of [`pull`] now perform.
///
/// What blocks is exactly the merged record with an OPEN layer still above it
/// ([`under_an_open_layer`]), which is the whole lossy class and nothing more.
/// Such a record is either below where the replay starts - the survivors are
/// then rebuilt on a parent that predates the merge - or inside the range
/// [`cascade_replays`] walks, where it is skipped as not-open and the layer
/// above it is rebuilt without it.
///
/// A merged record with NO open layer above it is neither, and the invariant
/// that says so is about the records a repair touches rather than about how
/// far its walk runs (the walk may well run past such a record, in a chain
/// like open, declined, open, merged): a replay only ever rebuilds OPEN
/// records, and only ever onto the record below the one it is rebuilding, so
/// a merged record with nothing open above it has no tree rebuilt on top of
/// it. Retargets name only open records too, so it is never pointed anywhere
/// either. A withdrawal below it repairs the chain without touching what
/// merged.
fn merged_layer_blocking_repair(state: &OriginState) -> Option<u64> {
    under_an_open_layer(state)
        .iter()
        .find(|p| p.status == ProposalStatus::Merged)
        .map(|p| p.number)
}

/// The refusal a chain carrying a merged layer earns, with the way out named:
/// the merge has to be pulled in before the chain around it can be rebuilt.
fn merged_layer_blocks_repair(number: u64) -> RemoteError {
    RemoteError::Refused(format!(
        "proposal #{number} has merged and this domain has not pulled it in yet, so the layers around it cannot be rebuilt without losing what it brought; pull this domain first, then try again"
    ))
}

/// Repairs the open chain around every hole it records, in the one order the
/// forge accepts: dissolve, replay, retarget, recreate.
///
/// A hole is a recorded layer that is no longer open - the layer a withdrawal
/// just closed, or one settled out from under this machine. Every layer above
/// a hole sits on a commit that is no longer the chain, so the first survivor
/// above the LOWEST hole is replayed onto the layer below it (the trunk, for a
/// hole at the bottom) and [`cascade_replays`] carries the rest of the chain
/// up from there. Each survivor that directly follows a hole then has its pull
/// request retargeted at the branch below it, since the branch it pointed at
/// is going away.
///
/// A Merged record is a hole this cannot fill: the refusal
/// ([`merged_layer_blocks_repair`]) comes before the first call, and the pull
/// that consumes the merge is what unblocks it.
///
/// A Withdrawn or Declined record leaves the chain for history here, and its
/// branch is queued for [`retire_branches`] in the same step, so a branch is
/// deleted on the forge whichever operation finished the repair.
///
/// A chain with NO hole in it takes a shorter path, and taking it matters as
/// much as the long one. Every member is still a member there; what came
/// apart is only where a branch stands, which is what a cascade that died
/// half-way leaves ([`first_misaligned_layer`]). The membership is intact, so
/// there is nothing to dissolve and nothing to recreate: the layers from the
/// break up are re-based and that is the repair. Run through the long path
/// instead, such a chain would churn the stack number on every share it ever
/// sees and never once move the branch that is actually stale.
///
/// Why the order is not negotiable: a stacked proposal cannot be retargeted at
/// all (the forge answers 422), so the stack has to be dissolved before the
/// first `update_proposal` base call; and a recreate can only succeed once
/// every member's base ref points where the new chain says it does, so it
/// comes after the retargets. A dissolve of a stack that is already gone is a
/// 404 and means the work is done, not that it failed.
///
/// Every step is idempotent, because this runs again from the top whenever a
/// previous attempt died halfway: re-dissolving 404s, a retarget that is
/// already applied is a no-op, and a recreate over the survivors produces the
/// same chain whatever a previous run got through. The caller clears
/// [`crate::state::OriginState::repair_pending`] by letting this finish; a
/// failure leaves it set and the next withdraw or share resumes.
async fn repair_chain(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
    state_dir: &Path,
) -> Result<RepairOutcome, RemoteError> {
    // A merged layer is not a hole this can close: refuse before anything is
    // dissolved, replayed or retargeted.
    if let Some(number) = merged_layer_blocking_repair(state) {
        return Err(merged_layer_blocks_repair(number));
    }

    // A chain with no hole in it has nothing to dissolve and nothing to
    // recreate: every member is still a member, and what came apart is only
    // where the branches stand. That is a cascade that died half-way, and the
    // whole repair is to re-base the layers above the break onto the head
    // below it. Dissolving an intact membership would churn the stack number
    // on every later share and still leave the stale branch where it was.
    let intact = state
        .proposals
        .iter()
        .all(|p| p.status == ProposalStatus::Open);
    if intact && let Some((index, parent)) = first_misaligned_layer(state) {
        if let Some(above) = ensure_cascade_ready(provider, spec, state, index).await? {
            return Err(upper_layer_diverged(&above));
        }
        cascade_replays(provider, spec, state, state_dir, index, parent).await?;
        state.repair_pending = false;
        // This path never links anything: the membership was never dissolved,
        // so there is nothing to recreate. That leaves one case it must not
        // pass over in silence - a chain of two or more open layers with no
        // recorded stack number is not grouped on the forge at all, and with
        // the debt unrecorded nothing ever groups it (`chain_is_stacked`
        // reads exactly this pair, and answers false, which drops the domain
        // onto the unstacked flows for good). Record it, and the next
        // operation's `retry_stack_link` pays it off - the same honest
        // degradation the long path records when its recreate fails.
        // `first_misaligned_layer` needs a layer below the break, so an
        // intact chain that got here has at least two open layers by
        // construction.
        if state.stack_number.is_none() {
            state.stack_link_pending = true;
        }
        state.save(state_dir)?;
        return Ok(RepairOutcome {
            repaired: true,
            restacked: None,
        });
    }

    // The plan is read off the recorded chain before a single call is made:
    // where the replay starts, what it starts from, and which survivors have
    // to be pointed at a new base branch.
    let mut first_survivor: Option<usize> = None;
    let mut parent_head: Option<String> = None;
    let mut retargets: Vec<(u64, String)> = Vec::new();
    {
        let mut below: Option<&Proposal> = None;
        let mut after_hole = false;
        for (index, prop) in state.proposals.iter().enumerate() {
            if prop.status != ProposalStatus::Open {
                after_hole = true;
                continue;
            }
            if after_hole {
                if first_survivor.is_none() {
                    first_survivor = Some(index);
                    parent_head = below.and_then(|p| p.head_commit.clone());
                }
                retargets.push((
                    prop.number,
                    below
                        .map(|p| p.branch.clone())
                        .unwrap_or_else(|| spec.branch.clone()),
                ));
                after_hole = false;
            }
            below = Some(prop);
        }
    }

    // Nothing is written until every layer the cascade replays is known to be
    // replayable and known to be ours, so a chain that cannot be healed - or
    // one carrying a reviewer's commits above the hole - is refused before the
    // dissolve rather than halfway up.
    if let Some(index) = first_survivor
        && let Some(above) = ensure_cascade_ready(provider, spec, state, index).await?
    {
        return Err(upper_layer_diverged(&above));
    }

    let mut outcome = RepairOutcome::default();

    if let Some(stack) = state.stack_number {
        match provider.dissolve_stack(spec, stack).await {
            Ok(()) => {}
            // Already gone: an earlier attempt at this repair got this far, or
            // the forge dropped the stack itself. Either way it is done.
            Err(RemoteError::Api { status: 404, .. }) => {
                tracing::debug!("stack {stack} was already dissolved");
            }
            Err(RemoteError::StacksUnsupported) => {
                tracing::debug!("this forge no longer serves stacks; nothing to dissolve");
            }
            Err(e) => return Err(e),
        }
        state.stack_number = None;
        outcome.repaired = true;
        state.save(state_dir)?;
    }

    if let Some(index) = first_survivor {
        let parent = parent_head.unwrap_or_else(|| state.base_commit.clone());
        cascade_replays(provider, spec, state, state_dir, index, parent).await?;
        outcome.repaired = true;
    }

    for (number, base) in &retargets {
        provider
            .update_proposal(spec, *number, None, None, Some(base))
            .await?;
        outcome.repaired = true;
    }

    // A layer this machine withdrew, and one the forge declined out from under
    // it, both leave the chain for history here, once the survivors above them
    // stand on their own again. Each keeps the status it settled with, the way
    // a share's supersede step records a declined proposal: the chain is what
    // is being repaired, and a hole that stayed behind in `proposals` would
    // have the next repair walk it all over again.
    //
    // Each one's branch is queued here too, before the record leaves the chain
    // (where its pull requests belong is read off its place in the chain).
    // This is the one step every settle passes through: a withdrawal whose
    // repair died after the status flip never reaches its own queue call, and
    // the repair the next share or withdraw finishes is what settles it.
    // `queue_retired` keeps an entry that is already there, so the
    // withdrawal's own call after a repair that did finish changes nothing.
    let settled: Vec<Proposal> = state
        .proposals
        .iter()
        .filter(|p| {
            matches!(
                p.status,
                ProposalStatus::Withdrawn | ProposalStatus::Declined
            )
        })
        .cloned()
        .collect();
    if !settled.is_empty() {
        for record in &settled {
            let why = if record.status == ProposalStatus::Withdrawn {
                RetireWhy::Withdrawn
            } else {
                RetireWhy::Declined
            };
            let onto = merged_into(state, record.number);
            queue_retired(state, record, why, onto);
        }
        state.proposals.retain(|p| {
            !matches!(
                p.status,
                ProposalStatus::Withdrawn | ProposalStatus::Declined
            )
        });
        for record in settled {
            state.push_history(record);
        }
    }

    let open: Vec<u64> = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .map(|p| p.number)
        .collect();
    if open.len() >= 2 {
        match provider.create_stack(spec, &open).await {
            Ok(info) => {
                state.stack_number = Some(info.number);
                state.stack_link_pending = false;
                outcome.restacked = Some(info.number);
                outcome.repaired = true;
            }
            Err(e) => {
                // The pull requests are all there and correctly based; only
                // the grouping is missing, which is the degraded chain
                // `stack_link_pending` records and the next operation retries.
                tracing::debug!(
                    "re-linking the repaired chain failed; it stays degraded until the next operation: {e}"
                );
                state.stack_number = None;
                state.stack_link_pending = true;
            }
        }
    } else {
        // One layer is not a chain, so there is no stack to name.
        state.stack_number = None;
        state.stack_link_pending = false;
    }

    state.repair_pending = false;
    state.save(state_dir)?;
    Ok(outcome)
}

/// Finishes a repair a previous operation left half-done, and heals a chain
/// that came apart without one, before the caller does any work of its own.
///
/// Two entry conditions, both cheap to test. [`OriginState::repair_pending`]
/// says a withdrawal died between its dissolve and its recreate; the recorded
/// chain is then re-read against the forge, since a layer this machine closed
/// before dying is still recorded Open here, and one `proposal_state` per open
/// layer settles that. [`stack_shape_broken`] says the chain and the stack
/// disagree with no repair ever having been marked - the residue of a layer
/// settled out of the chain by a share, which leaves a stack the forge will
/// refuse to extend for as long as it stands.
///
/// A layer the forge reports closed while a repair is pending is recorded as
/// [`ProposalStatus::Withdrawn`] rather than Declined: this machine closed it,
/// in the withdrawal that never finished. A layer that merged in the meantime
/// keeps its Merged status and stays for [`pull`] to consume - and blocks the
/// repair until it has been ([`merged_layer_blocking_repair`]).
///
/// One consequence of where this is called from: both call sites sit behind
/// the stacked path, so turning `github.stacks` off strands a pending repair
/// exactly as it stands until the setting is turned back on. That is the
/// intended trade - a repair is stack work, and a machine that has been told
/// not to use stacks should not be making stack calls - but a chain left
/// mid-repair stays mid-repair meanwhile.
async fn finish_pending_repair(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
    state_dir: &Path,
) -> Result<RepairOutcome, RemoteError> {
    if !state.repair_pending && !stack_shape_broken(state) {
        return Ok(RepairOutcome::default());
    }

    if state.repair_pending {
        let open: Vec<u64> = state
            .proposals
            .iter()
            .filter(|p| p.status == ProposalStatus::Open)
            .map(|p| p.number)
            .collect();
        let mut dirty = false;
        for number in open {
            let live = provider.proposal_state(spec, number).await?;
            let status = match live {
                ProposalState::Open => continue,
                ProposalState::Merged => ProposalStatus::Merged,
                ProposalState::Declined => ProposalStatus::Withdrawn,
            };
            if let Some(record) = state.proposals.iter_mut().find(|p| p.number == number) {
                record.status = status;
                record.pending_head_commit = None;
                dirty = true;
            }
        }
        if dirty {
            state.save(state_dir)?;
        }
    }

    repair_chain(provider, spec, state, state_dir).await
}

/// Withdraws a share proposal: closes its pull request on the forge (an Open
/// one), queues its branch for `retire_branches`, which deletes it unless an
/// open pull request is based on it or comes from it (then it is kept and
/// named in `kept_branches`), optionally restores the shared files to their
/// pre-share content, and moves the record to history as
/// [`ProposalStatus::Withdrawn`].
///
/// Target: `proposal_number`, or the single Open proposal when `None`; on a
/// stacked chain with no number the target is the TOP open layer, since that
/// is the layer nothing is built on. No open proposal, or a multi-open chain
/// this machine does not know as a stack (residue from before stacking), is
/// [`RemoteError::NoWithdrawTarget`] listing every candidate, and a named
/// number that is not among the open or declined records is
/// [`RemoteError::ProposalNotFound`]. A close failure aborts the whole
/// withdraw with the error and nothing else changed. Without `revert` the
/// working tree is untouched; with it, files still matching what was proposed
/// are restored (base-tree content for Modified/Deleted, deletion for Added)
/// and diverged ones are skipped - newer work is never destroyed. On a chain
/// the pre-share content of a path a LOWER layer added is that layer's rather
/// than the trunk's, so it is fetched back from the blob that layer's record
/// names; a path nothing can speak for is named in
/// [`WithdrawReport::skipped_reverts`] and left exactly as it stands.
///
/// Taking a layer out of a stacked chain is more than a close: the layers
/// above it sit on a commit that is about to be nothing, and the forge refuses
/// to retarget a proposal while it is stacked. So the chain is repaired around
/// the hole, in `repair_chain`'s order - dissolve, replay the survivors onto
/// the layer below the hole, retarget the first of them, recreate the stack
/// when two or more layers survive - with
/// [`crate::state::OriginState::repair_pending`] set from before the dissolve
/// until after the recreate, so a process that dies mid-repair is finished by
/// the next withdraw or share rather than leaving a wedged chain. The
/// withdrawn layer's own branch is queued once the repair is durable and
/// deleted by the cleanup at the end, once no open pull request uses it.
///
/// Only the close is atomic: a failure later, inside the revert loop, leaves
/// the pull request closed on the forge while the record is still locally
/// Open, since the state save comes last. That heals itself rather than
/// needing repair - the next [`status`] or [`pull`] classifies the closed
/// pull request and flips the record to Declined, and a retried withdraw then
/// takes the Declined path (no second close, the remaining files reverted).
///
/// `stacks_allowed` carries `github.stacks` through to the stack repair a
/// withdrawal of a stacked layer needs; a fallback withdrawal ignores it.
///
/// `reflection` is the domain's Reflection mode in effect, the one a share
/// detects with ([`ShareOptions::reflection`]): a layer shared while a
/// switch was pending carries engrams under `reflections/`, and its revert
/// reaches them as long as the switch is still pending.
///
/// A withdrawal ends by pruning the copies of proposed files to what the
/// records it saved still carry, so the withdrawn layer's copies go.
#[allow(clippy::too_many_arguments)]
pub async fn withdraw(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    proposal_number: Option<u64>,
    revert: bool,
    stacks_allowed: bool,
    reflection: crystalline_core::ReflectionMode,
) -> Result<WithdrawReport, RemoteError> {
    let result = withdraw_inner(
        provider,
        spec,
        domain_root,
        state_dir,
        proposal_number,
        revert,
        stacks_allowed,
        reflection,
    )
    .await;
    prune_proposed_copies_after(state_dir);
    result
}

/// The body of [`withdraw`], before its prune.
#[allow(clippy::too_many_arguments)]
async fn withdraw_inner(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    proposal_number: Option<u64>,
    revert: bool,
    stacks_allowed: bool,
    reflection: crystalline_core::ReflectionMode,
) -> Result<WithdrawReport, RemoteError> {
    let mut state = OriginState::load(state_dir)?.ok_or_else(|| {
        RemoteError::Refused(
            "this domain has no origin state; add the domain from its origin first".to_string(),
        )
    })?;

    // The same capability question a share asks, and the same cached answer:
    // whether this origin's chains are stacks at all decides both how a target
    // is resolved and whether a repair is owed.
    let stacked_path =
        stacks_available(provider, spec, &mut state, state_dir, stacks_allowed).await?;

    // A repair a previous operation left half-done, or a chain that came apart
    // without one, is finished before this withdrawal picks its own target:
    // the target set itself changes when a settled layer leaves the chain.
    let mut report = WithdrawReport::default();
    if stacked_path {
        let entry = finish_pending_repair(provider, spec, &mut state, state_dir).await?;
        report.repaired = entry.repaired;
        report.restacked = entry.restacked;
        // A link still owed to the forge is settled here too (spec 9.2 names
        // share, withdraw and status): the repair below dissolves and
        // recreates, and it can only do that over a chain the forge holds.
        retry_stack_link(provider, spec, &mut state, state_dir).await;
    }

    let proposal = match proposal_number {
        Some(number) => state
            .proposals
            .iter()
            .find(|p| p.number == number)
            .cloned()
            .ok_or(RemoteError::ProposalNotFound { number })?,
        None => {
            let open: Vec<&Proposal> = state
                .proposals
                .iter()
                .filter(|p| p.status == ProposalStatus::Open)
                .collect();
            let stacked_chain = stacked_path && chain_is_stacked(&state);
            match open.as_slice() {
                [single] => (*single).clone(),
                // On a stacked chain the default target is the TOP layer: it
                // is the one nothing is built on, so withdrawing it costs no
                // replay. A multi-open chain this machine does not know as a
                // stack is the legacy shape, and there the caller has to say.
                [.., top] if stacked_chain => (*top).clone(),
                _ => {
                    return Err(RemoteError::NoWithdrawTarget {
                        open: open.iter().map(|p| p.number).collect(),
                        declined: state
                            .proposals
                            .iter()
                            .filter(|p| p.status == ProposalStatus::Declined)
                            .map(|p| p.number)
                            .collect(),
                    });
                }
            }
        }
    };
    if proposal.status == ProposalStatus::Merged {
        // A Merged record can genuinely stand here: `status` flips one to
        // Merged without consuming it, and only the next pull moves it to
        // history. Withdrawing a merged proposal is refused outright.
        return Err(RemoteError::Refused(format!(
            "proposal #{} has already merged and cannot be withdrawn",
            proposal.number
        )));
    }

    report.number = proposal.number;

    // Where this layer sits, and what stands below it: both are read before a
    // single call, because the repair moves the record out of the chain and
    // the revert still needs the layers underneath it to restore from.
    let index = state
        .proposals
        .iter()
        .position(|p| p.number == proposal.number);
    let below: Vec<Proposal> = match index {
        Some(index) => state.proposals[..index]
            .iter()
            .filter(|p| p.status == ProposalStatus::Open)
            .cloned()
            .collect(),
        None => Vec::new(),
    };
    let open_layers = state
        .proposals
        .iter()
        .filter(|p| p.status == ProposalStatus::Open)
        .count();
    // A repair is owed when this layer really is part of a chain: a stack the
    // forge holds, or a second open layer that would be left dangling.
    let repair_owed = stacked_path
        && proposal.status == ProposalStatus::Open
        && chain_is_stacked(&state)
        && (state.stack_number.is_some() || open_layers >= 2);

    if let (true, Some(index)) = (repair_owed, index) {
        // Nothing is written until every layer above this one can be replayed:
        // a chain left half re-based is worse than one never touched. A merged
        // layer this domain has not pulled in is the other refusal, and it
        // belongs here rather than inside the repair, so the pull request is
        // never closed for a repair that then cannot run.
        ensure_replayable(&state, index + 1)?;
        if let Some(number) = merged_layer_blocking_repair(&state) {
            return Err(merged_layer_blocks_repair(number));
        }
        provider.close_proposal(spec, proposal.number).await?;
        report.closed = true;
        // From here the chain is knowingly inconsistent, and the flag says so
        // until the recreate lands. The withdrawn record stays in the chain,
        // marked, so the repair can see where the hole is; `repair_chain`
        // settles it to history once the survivors stand on their own.
        state.proposals[index].status = ProposalStatus::Withdrawn;
        state.repair_pending = true;
        state.save(state_dir)?;

        let outcome = repair_chain(provider, spec, &mut state, state_dir).await?;
        report.repaired |= outcome.repaired;
        report.restacked = outcome.restacked.or(report.restacked);

        // `repair_chain` queued this branch when it settled the record; this
        // call keeps that entry and is here for the record a repair did not
        // settle. Before the revert either way, so a revert that fails cannot
        // lose the branch; the pass at the end deletes it once nothing uses
        // it, or the next pull does.
        let onto = withdrawn_onto(&state, &below);
        queue_retired(&mut state, &proposal, RetireWhy::Withdrawn, onto);
        state.save(state_dir)?;

        if revert {
            revert_layer_files(
                provider,
                spec,
                domain_root,
                state_dir,
                &state.files,
                &proposal,
                &below,
                reflection,
                &mut report,
            )
            .await?;
        }

        retire_branches(provider, spec, &mut state, state_dir).await;
        return Ok(report);
    }

    // Close first: a failure here aborts with nothing else changed. A
    // Declined proposal is already closed on the forge.
    if proposal.status == ProposalStatus::Open {
        provider.close_proposal(spec, proposal.number).await?;
        report.closed = true;
    }
    // Queued before the revert, so a revert that fails cannot lose it.
    let onto = withdrawn_onto(&state, &below);
    queue_retired(&mut state, &proposal, RetireWhy::Withdrawn, onto);
    state.save(state_dir)?;

    if revert {
        revert_layer_files(
            provider,
            spec,
            domain_root,
            state_dir,
            &state.files,
            &proposal,
            &below,
            reflection,
            &mut report,
        )
        .await?;
    }

    state.proposals.retain(|p| p.number != proposal.number);
    let mut record = proposal.clone();
    record.status = ProposalStatus::Withdrawn;
    state.push_history(record);
    state.save(state_dir)?;

    retire_branches(provider, spec, &mut state, state_dir).await;
    Ok(report)
}

/// One path a discard is asked to put back, with the digest of the current
/// side the caller looked at: the digest of an addition or a modification,
/// `None` for a deletion, whose current side is absence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardTarget {
    /// The path, in either spelling (see [`resolve_local_change`]).
    pub path: String,
    /// The digest of the current side the caller looked at.
    pub sha256: Option<String>,
}

/// Why one target of a discard was left exactly as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscardRefusal {
    /// The current side no longer hashes to what the caller looked at.
    ChangedSince,
    /// The path is a team file and it matches the base again already.
    NotAChange,
    /// The content the path goes back to is not at hand: the detail says
    /// why.
    NoBaseCopy(Unrestorable),
    /// The proposal that carries the path (its number) has a share in
    /// flight: its branch may already carry content its record does not
    /// name, so what the proposal carries is not known here. A share into
    /// that proposal finishes it, and the discard works again.
    SharePending(u64),
    /// Not among this domain's local changes, a generated listing included.
    UnknownPath,
}

impl DiscardRefusal {
    /// The wire spelling every surface reports.
    pub fn code(self) -> &'static str {
        match self {
            DiscardRefusal::ChangedSince => "changed_since",
            DiscardRefusal::NotAChange => "not_a_change",
            DiscardRefusal::NoBaseCopy(_) => "no_base_copy",
            DiscardRefusal::SharePending(_) => "share_pending",
            DiscardRefusal::UnknownPath => "unknown_path",
        }
    }

    /// The wire spelling of why a [`DiscardRefusal::NoBaseCopy`] happened,
    /// `None` for every other refusal and for a trunk copy that is gone.
    pub fn detail(self) -> Option<&'static str> {
        match self {
            DiscardRefusal::NoBaseCopy(why) => why.code(),
            _ => None,
        }
    }

    /// The proposal a [`DiscardRefusal::SharePending`] names, `None` for
    /// every other refusal.
    pub fn proposal(self) -> Option<u64> {
        match self {
            DiscardRefusal::SharePending(number) => Some(number),
            _ => None,
        }
    }
}

/// Why the content a path goes back to is not at hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unrestorable {
    /// The proposal record names no blob (a record from before 0.17.0), so
    /// there is nothing to fetch the content from.
    NoBlobRecorded,
    /// No local copy, and no fetch was made: no credential, or no way to
    /// reach GitHub was given.
    NotFetched,
    /// GitHub did not give the blob: offline, gone, or an error.
    FetchFailed,
    /// The blob GitHub gave does not hash to the digest the record carries.
    DigestMismatch,
    /// A trunk path whose base snapshot copy is gone.
    BaseMissing,
}

impl Unrestorable {
    /// The wire spelling, `None` for [`Unrestorable::BaseMissing`], which has
    /// no detail of its own.
    pub fn code(self) -> Option<&'static str> {
        match self {
            Unrestorable::NoBlobRecorded => Some("no_blob_recorded"),
            Unrestorable::NotFetched => Some("not_fetched"),
            Unrestorable::FetchFailed => Some("fetch_failed"),
            Unrestorable::DigestMismatch => Some("digest_mismatch"),
            Unrestorable::BaseMissing => None,
        }
    }
}

/// What a discard measures against and restores from.
#[derive(Debug, Clone, Copy)]
pub struct DiscardBase<'a> {
    /// The tip the changes were detected against, with the source of every
    /// stamp ([`unshared_sources`], or the tip below a withdrawn layer in a revert).
    pub sources: &'a TipSources,
    /// The fetches that failed, by digest ([`fetch_proposed_copies`]).
    pub unrestorable: &'a BTreeMap<String, Unrestorable>,
}

/// One path whose content lives in a proposal record and has no local copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingCopy {
    /// The reported path.
    pub path: String,
    /// The proposal that carries it.
    pub number: u64,
    /// The digest of the shared content.
    pub sha256: String,
    /// The blob sha to fetch it by, `None` on a record from before 0.17.0.
    pub blob_sha: Option<String>,
}

/// The targets of a discard that would restore from a proposal record with
/// no local copy: a modification or a deletion whose stamp in `sources` is a
/// record's. Offline: it only reads the copy folder.
pub fn missing_proposed_copies(
    state_dir: &Path,
    sources: &TipSources,
    local: &LocalChanges,
    targets: &[DiscardTarget],
) -> Result<Vec<MissingCopy>, RemoteError> {
    let mut missing = Vec::new();
    for target in targets {
        let Some(change) = resolve_local_change(local, &target.path) else {
            continue;
        };
        if matches!(change, LocalChange::Added { .. }) {
            continue;
        }
        let path = change.path();
        let Some((
            _,
            TipSource::Record {
                number,
                sha256,
                blob_sha,
                pending: false,
            },
        )) = sources.get(path)
        else {
            // A trunk path, or a record with a push in flight: the discard
            // refuses that one without its content, so nothing is fetched.
            continue;
        };
        if state::read_proposed_copy(state_dir, sha256)?.is_some() {
            continue;
        }
        missing.push(MissingCopy {
            path: path.to_string(),
            number: *number,
            sha256: sha256.clone(),
            blob_sha: blob_sha.clone(),
        });
    }
    Ok(missing)
}

/// What [`fetch_proposed_copies`] could not get.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchedCopies {
    /// Each digest that is still missing, with why.
    pub unrestorable: BTreeMap<String, Unrestorable>,
    /// Whether GitHub refused the credential on one of the reads
    /// ([`RemoteError::AuthExpired`]), so the caller can drop it as every
    /// other verb does.
    pub auth_expired: bool,
}

/// Fetches the content of each missing copy from GitHub by the blob sha its
/// record names, checks it against the record's digest and keeps it as a
/// local copy, so the next discard of the same content is offline.
///
/// One read per distinct digest. Never an error for the whole call: a record
/// with no blob sha, a failed read and content that does not hash to the
/// digest each name their digest in the result, and nothing is written for
/// them. The bytes are kept exactly as fetched, never normalized.
pub async fn fetch_proposed_copies(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state_dir: &Path,
    missing: &[MissingCopy],
) -> FetchedCopies {
    let mut out = FetchedCopies::default();
    let mut seen = BTreeSet::new();
    for copy in missing {
        if !seen.insert(copy.sha256.clone()) {
            continue;
        }
        let Some(blob_sha) = copy.blob_sha.as_deref() else {
            out.unrestorable
                .insert(copy.sha256.clone(), Unrestorable::NoBlobRecorded);
            continue;
        };
        let why = match provider.blob(spec, blob_sha).await {
            Ok(bytes) if state::sha256_hex(&bytes) == copy.sha256 => {
                match state::write_proposed_copy(state_dir, &bytes) {
                    Ok(_) => continue,
                    Err(e) => {
                        tracing::warn!(
                            "could not keep the fetched copy of {} from #{}: {e}",
                            copy.path,
                            copy.number
                        );
                        Unrestorable::FetchFailed
                    }
                }
            }
            Ok(_) => {
                tracing::debug!(
                    "the blob #{} records for {} does not hash to its recorded digest",
                    copy.number,
                    copy.path
                );
                Unrestorable::DigestMismatch
            }
            Err(e) => {
                tracing::debug!(
                    "fetching #{}'s copy of {} failed: {e}",
                    copy.number,
                    copy.path
                );
                if matches!(e, RemoteError::AuthExpired { .. }) {
                    out.auth_expired = true;
                }
                Unrestorable::FetchFailed
            }
        };
        out.unrestorable.insert(copy.sha256.clone(), why);
    }
    out
}

/// What [`discard_local_files`] did, path by path, in the order asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscardReport {
    /// Reported paths written back from the base copy (a modification or a
    /// deletion).
    pub restored: Vec<String>,
    /// Reported paths removed from the working tree (an addition).
    pub deleted: Vec<String>,
    /// Paths left as they stand, each with its reason. A refused path never
    /// stops the others.
    pub refused: Vec<(String, DiscardRefusal)>,
}

/// Put each of `targets` back the way `base` has it: the loop a withdrawal's
/// revert has always run, addressable by path and free of any provider.
///
/// Per target, in order: resolve it against `local` (both spellings; a path
/// that is a base file but no longer differs is [`DiscardRefusal::NotAChange`],
/// anything else unresolved is [`DiscardRefusal::UnknownPath`]); join it
/// through `checked_working_path` at its on-disk spelling; read the current
/// file and compare its digest with what the caller looked at, the guard
/// `revert_layer_files` keeps, so newer work is never destroyed
/// ([`DiscardRefusal::ChangedSince`]); then act. An addition is removed, and
/// a modification or a deletion is written back to what its stamp in
/// `base.sources` describes: the base snapshot copy for a trunk stamp, the
/// local copy of the shared content for a stamp an open or merged proposal
/// set. A path whose content is not at hand is
/// [`DiscardRefusal::NoBaseCopy`] with nothing written, and its
/// [`Unrestorable`] says why: the failed fetch named in `base.unrestorable`,
/// [`Unrestorable::NoBlobRecorded`] for a record with no blob sha,
/// [`Unrestorable::NotFetched`] for any other record with no copy, and
/// [`Unrestorable::BaseMissing`] for a trunk path whose base copy is gone.
/// This never fetches: a caller that can reach GitHub runs
/// [`missing_proposed_copies`] and [`fetch_proposed_copies`] first.
///
/// Every path in the report is the reported spelling, the one the caller
/// named it by; the write itself lands at the on-disk spelling, so a
/// case-only rename never gains a second copy.
pub fn discard_local_files(
    domain_root: &Path,
    state_dir: &Path,
    base: &DiscardBase<'_>,
    local: &LocalChanges,
    targets: &[DiscardTarget],
) -> Result<DiscardReport, RemoteError> {
    let mut report = DiscardReport::default();
    for target in targets {
        let Some(change) = resolve_local_change(local, &target.path) else {
            let normalized = normalize_selected_path(&target.path);
            let reason = if !crystalline_core::is_index_path(&normalized)
                && base.sources.contains_key(&normalized)
            {
                DiscardRefusal::NotAChange
            } else {
                DiscardRefusal::UnknownPath
            };
            report.refused.push((target.path.clone(), reason));
            continue;
        };
        let path = change.path().to_string();
        let wt_path = checked_working_path(state_dir, domain_root, local.disk_path(&path))?;
        let current = read_optional_file(&wt_path)?;
        let current_sha = current.as_deref().map(state::sha256_hex);
        let diverged = match change {
            LocalChange::Added { .. } | LocalChange::Modified { .. } => {
                current_sha.as_deref() != target.sha256.as_deref()
            }
            LocalChange::Deleted { .. } => current.is_some() || target.sha256.is_some(),
        };
        if diverged {
            report.refused.push((path, DiscardRefusal::ChangedSince));
            continue;
        }
        match change {
            LocalChange::Added { .. } => {
                remove_working_file(&wt_path)?;
                report.deleted.push(path);
            }
            LocalChange::Modified { .. } | LocalChange::Deleted { .. } => {
                let restored = match base.sources.get(&path).map(|(_, source)| source) {
                    Some(TipSource::Record {
                        number,
                        pending: true,
                        ..
                    }) => Err(DiscardRefusal::SharePending(*number)),
                    Some(TipSource::Record {
                        sha256, blob_sha, ..
                    }) => state::read_proposed_copy(state_dir, sha256)?.ok_or_else(|| {
                        DiscardRefusal::NoBaseCopy(
                            base.unrestorable.get(sha256).copied().unwrap_or(
                                if blob_sha.is_none() {
                                    Unrestorable::NoBlobRecorded
                                } else {
                                    Unrestorable::NotFetched
                                },
                            ),
                        )
                    }),
                    Some(TipSource::Trunk) | None => state::read_base_file(state_dir, &path)?
                        .ok_or(DiscardRefusal::NoBaseCopy(Unrestorable::BaseMissing)),
                };
                match restored {
                    Ok(bytes) => {
                        write_working_file(&wt_path, &bytes)?;
                        report.restored.push(path);
                    }
                    Err(why) => report.refused.push((path, why)),
                }
            }
        }
    }
    Ok(report)
}

/// Puts the working tree back the way it stood before `proposal` was shared,
/// for every file the proposal itself changed and no other.
///
/// A file that diverged since sharing is never touched: the recorded digest is
/// what says whether the local copy is still the one that was proposed, and
/// anything else is newer work. What a restore reads from is what the tip of
/// the layers `below` says the path was ([`tip_sources_over`]): the base
/// snapshot for a trunk path, and for a path a lower layer carries, that
/// layer's content - its local copy, or, for a layer shared by a version
/// before 0.37.0, the blob its record names, fetched by sha and CHECKED
/// against the record's digest before it is kept and written. A record with
/// no blob sha, a fetch that fails and content that does not hash to what was
/// recorded all leave the path exactly as it stands and name it in
/// [`WithdrawReport::skipped_reverts`]. A withdrawal is never failed over a
/// file that cannot be put back.
///
/// **Every path here is opened at its spelling on disk, never at the recorded
/// one.** A proposal records the base snapshot's spelling, and on a
/// case-sensitive filesystem that spelling opens nothing once the file has
/// been re-cased. Without the detector's map the `Deleted` arm reads an absent
/// file, calls it undiverged and writes the base content back - which lands a
/// second copy of an engram inside a tracked domain, beside the real one. That
/// is a write into somebody's knowledge rather than a read that fails loudly,
/// so this is the one place in a withdrawal where the two channels may not be
/// confused. The reports keep naming the recorded spelling, which is the one
/// the forge and every other surface know.
///
/// The spellings are resolved against the trunk with the layers `below` laid
/// over it, not against the trunk alone. Both kinds of restore need that: one
/// restores from the base snapshot, whose paths are the trunk's, and the other
/// restores a path only a lower layer ever carried, so a trunk-only detection
/// would return that path's recorded spelling unchanged and duplicate exactly
/// the file it was meant to leave alone. [`LocalChanges::disk_paths`] records
/// an adoption even where it produced no change, which is what makes a map
/// built for detection answer a question about replay.
///
/// One residue: a path this layer *added* is in neither the trunk nor a layer
/// below, so no adoption can be recorded for it and an added file that was
/// re-cased after sharing is left standing rather than removed. That fails
/// towards keeping a file, and the alternative would be deleting one on a
/// guess.
///
/// The detection walks and hashes the domain, and its failure is a new one
/// after the forge proposal has already been closed. That is the same
/// inconsistency a failing [`write_working_file`] here has always been able to
/// produce, so it is not new in kind: the withdrawal is recorded on the forge
/// and the working tree is left as it stands.
#[allow(clippy::too_many_arguments)]
async fn revert_layer_files(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    base: &BTreeMap<String, BaseStamp>,
    proposal: &Proposal,
    below: &[Proposal],
    reflection: crystalline_core::ReflectionMode,
    report: &mut WithdrawReport,
) -> Result<(), RemoteError> {
    let layers: Vec<&Proposal> = below.iter().collect();
    let sources = tip_sources_over(base, &layers);
    let stamps = tip_stamps(&sources);
    // The detection a share made, with the Reflection mode in effect: while a
    // switch is pending, the engrams still under `reflections/` were shared
    // and are reverted like any other file.
    let local = plain_changes_off_runtime(domain_root, stamps, reflection, Digests::Exact).await?;
    let targets: Vec<DiscardTarget> = proposal
        .files
        .iter()
        .map(|pf| DiscardTarget {
            path: pf.path.clone(),
            sha256: pf.sha256.clone(),
        })
        .collect();
    // A lower layer shared by a version before 0.37.0 has no local copy, so
    // its content is fetched here, once per digest, before the loop runs.
    let missing = missing_proposed_copies(state_dir, &sources, &local, &targets)?;
    let fetched = fetch_proposed_copies(provider, spec, state_dir, &missing).await;
    let discard_base = DiscardBase {
        sources: &sources,
        unrestorable: &fetched.unrestorable,
    };
    let discarded = discard_local_files(domain_root, state_dir, &discard_base, &local, &targets)?;
    report.restored.extend(discarded.restored);
    report.deleted.extend(discarded.deleted);
    for (path, reason) in discarded.refused {
        match reason {
            DiscardRefusal::ChangedSince => report.skipped_diverged.push(path),
            // The content the path stood at below this layer is not at hand:
            // no blob to fetch it by, a fetch that failed, content that did
            // not check, or a base copy that is gone. A lower layer with a
            // share in flight is the same case: what it carries is not known.
            DiscardRefusal::NoBaseCopy(_) | DiscardRefusal::SharePending(_) => {
                report.skipped_reverts.push(path)
            }
            // A proposed file that no longer differs from the tip is already
            // where a revert would put it, and a path the detection cannot
            // name (a re-cased addition, see the doc comment) is left
            // standing rather than removed on a guess: both are the
            // "diverged" outcome the report has always used for a file it
            // did not touch.
            // While the Reflection is in effect the detection leaves its
            // folder out, so a path a pending share carried there is no
            // change of the engrams any more: it is the Reflection's, not a
            // file that moved on.
            DiscardRefusal::NotAChange | DiscardRefusal::UnknownPath
                if reflection == crystalline_core::ReflectionMode::Effective
                    && crystalline_core::reflection::is_under_reflections(&path) =>
            {
                report.skipped_reflection.push(path)
            }
            DiscardRefusal::NotAChange | DiscardRefusal::UnknownPath => {
                report.skipped_diverged.push(path)
            }
        }
    }
    Ok(())
}

/// Resolves one recorded conflict at `path`: settles it per `resolution`,
/// clears its recorded conflict copies and drops it from state.
///
/// Errors with [`RemoteError::ConflictNotFound`], naming `path` and listing
/// every currently open conflict path, when there is no open conflict there.
/// Offline: this never talks to a provider.
///
/// **The two writing arms open the file at its spelling on disk, never at the
/// recorded one.** A conflict is recorded at the base snapshot's spelling, and
/// on a case-sensitive filesystem that spelling opens nothing once the file
/// has been re-cased - which is itself how the conflict came to be recorded:
/// with nothing at the recorded spelling the merge sees a deleted local file
/// and an upstream edit, and asks. Writing the answer there would put the
/// person's own hand-merged body at a path nothing reads, leave the file they
/// can see at its pre-merge content and then clear the conflict, so a
/// resolution that reports success would silently not be there.
/// [`Resolution::Theirs`] lands the milder shape of the same mistake, a second
/// copy of the engram beside the real one. `path` and
/// [`ResolveReport::resolved`] keep naming the recorded spelling, which is the
/// one the conflict, the forge and every other surface know.
///
/// The map is a detection over the base snapshot, which the pull that recorded
/// the conflict advanced past it, so the recorded spelling is still a base
/// entry there and the fold adopts whatever the disk spells it.
/// That detection walks and hashes the domain, so it is paid only by the arms
/// that write: [`Resolution::Mine`] keeps the local file untouched and needs
/// neither the path nor the walk's failure mode.
pub async fn resolve(
    domain_root: &Path,
    state_dir: &Path,
    path: &str,
    resolution: Resolution<'_>,
) -> Result<ResolveReport, RemoteError> {
    let mut state = OriginState::load(state_dir)?.ok_or_else(|| {
        RemoteError::Refused(
            "this domain has no origin state; add the domain from its origin first".to_string(),
        )
    })?;

    let conflict = state
        .conflicts
        .iter()
        .find(|c| c.path == path)
        .cloned()
        .ok_or_else(|| RemoteError::ConflictNotFound {
            path: path.to_string(),
            open: state.conflicts.iter().map(|c| c.path.clone()).collect(),
        })?;

    match resolution {
        Resolution::Mine => {}
        Resolution::Theirs => {
            let (_, upstream) = state::read_conflict_files(state_dir, &conflict.id)?;
            let local = files_on_disk(domain_root, &state.files).await?;
            let wt_path = checked_working_path(state_dir, domain_root, local.disk_path(path))?;
            match upstream {
                Some(bytes) => write_pulled_file(&wt_path, &bytes)?,
                // Upstream removed this path, but on a filesystem that
                // ignores letter case its file can be the file of a spelling
                // that stays (an upstream case-only rename). Removing it
                // would remove that file too, so the conflict is cleared and
                // the file stays.
                None if needed_by_another_spelling(
                    state_dir,
                    domain_root,
                    &state.files,
                    path,
                    &wt_path,
                )? => {}
                None => remove_working_file(&wt_path)?,
            }
        }
        Resolution::Merged(content) => {
            let local = files_on_disk(domain_root, &state.files).await?;
            let wt_path = checked_working_path(state_dir, domain_root, local.disk_path(path))?;
            write_pulled_file(&wt_path, content)?;
        }
    }

    state::clear_conflict(state_dir, &conflict.id)?;
    state.conflicts.retain(|c| c.id != conflict.id);
    state.save(state_dir)?;

    Ok(ResolveReport {
        resolved: path.to_string(),
        remaining: state.conflicts.len(),
    })
}

/// The two sides of the open conflict at `path` as bytes: what the folder
/// holds there and what the team holds, each `None` where that side has no
/// file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSides {
    /// The folder's file, read at its spelling on disk.
    pub folder: Option<Vec<u8>>,
    /// The team's file, as the pull recorded it.
    pub team: Option<Vec<u8>>,
}

/// Reads [`ConflictSides`] for the open conflict at `path`, so a caller can
/// keep a copy of the folder's file before [`Resolution::Theirs`] replaces it.
/// The folder's side is read where [`resolve`] writes, at the file's spelling
/// on disk, so the copy is of the very file the resolve overwrites.
///
/// Errors with [`RemoteError::ConflictNotFound`] as [`resolve`] does when no
/// conflict is open at `path`. Offline.
pub async fn conflict_sides(
    domain_root: &Path,
    state_dir: &Path,
    path: &str,
) -> Result<ConflictSides, RemoteError> {
    let state = OriginState::load(state_dir)?.ok_or_else(|| {
        RemoteError::Refused(
            "this domain has no origin state; add the domain from its origin first".to_string(),
        )
    })?;
    let conflict = state
        .conflicts
        .iter()
        .find(|c| c.path == path)
        .ok_or_else(|| RemoteError::ConflictNotFound {
            path: path.to_string(),
            open: state.conflicts.iter().map(|c| c.path.clone()).collect(),
        })?;
    let (_, team) = state::read_conflict_files(state_dir, &conflict.id)?;
    let local = files_on_disk(domain_root, &state.files).await?;
    let wt_path = checked_working_path(state_dir, domain_root, local.disk_path(path))?;
    Ok(ConflictSides {
        folder: read_optional_file(&wt_path)?,
        team,
    })
}

/// Handles the "nothing new upstream" outcome of a pull: refresh open
/// proposals (a proposal can still be declined without the branch moving),
/// consume any merged record, persist the result and report up to date.
///
/// The consumption is not an optimization. A merged record still sitting in
/// the chain blocks every repair around it ([`merged_layer_blocking_repair`]),
/// and the refusal's way out is "pull this domain first" - so a pull that
/// finds nothing new upstream has to finish that record off too, or the advice
/// names an operation that cannot clear it. No rebase is adopted here: the
/// trunk never moved, so nothing above the merge was rebased onto it.
///
/// `state.last_checked` is stamped and the state saved here on every
/// completed check, not only when a proposal transitioned or the etag moved.
/// "Last checked" means exactly that - the moment this function last ran to
/// completion - not "last time something else changed"; a poller finding
/// nothing new every five minutes but never touching the stamp on that path
/// leaves a domain's card frozen on its last real change for however long
/// that streak runs (17 hours, observed once, poller running the whole time
/// underneath it). The write is one small JSON file per origin per poll,
/// cheap beside the network round trip that produced this outcome.
///
/// `new_etag` is `Some` when this was reached from a moved branch that
/// happened to equal the base commit (carrying a possibly-new etag to store)
/// and `None` when the conditional probe answered Unchanged (nothing to
/// update).
async fn settle_up_to_date(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state_dir: &Path,
    mut state: OriginState,
    new_etag: Option<Option<String>>,
    cleanup: BranchCleanup,
) -> Result<PullReport, RemoteError> {
    let (transitions, _touched) = refresh_proposals(provider, spec, &mut state).await?;
    let etag = match &new_etag {
        Some(etag) => etag.clone(),
        None => state.ref_etag.clone(),
    };
    let base = state.base_commit.clone();
    let transitions = hold_back_late_merges(
        provider,
        spec,
        &mut state,
        transitions,
        etag.as_deref(),
        &base,
    )
    .await;
    consume_merged(&mut state);
    if let Some(etag) = new_etag {
        state.ref_etag = etag;
    }
    state.last_checked = Some(time::now());
    state.save(state_dir)?;
    // Branch cleanup once the state is durable, exactly as the moved-trunk
    // arm does it.
    if cleanup == BranchCleanup::Run {
        retire_branches(provider, spec, &mut state, state_dir).await;
    }
    Ok(PullReport {
        up_to_date: true,
        applied: Vec::new(),
        merged: Vec::new(),
        conflicts: Vec::new(),
        proposals: transitions,
        skipped_large: Vec::new(),
        re_baselined: false,
    })
}

/// Re-baselines a domain onto `head` when its base commit is gone upstream
/// (history rewritten, base garbage-collected). Downloads the head tree,
/// materializes only upstream files with no local counterpart (never
/// overwriting or deleting a local file that differs, which simply becomes a
/// local change against the new base), replaces the base snapshot wholesale
/// and keeps conflicts as they are.
///
/// **"No local counterpart" is asked at the spelling on disk.** The outgoing
/// base is detected against the working tree before it is replaced, so an
/// upstream path this domain already tracked under a spelling that differs
/// only in case resolves to the file that is really there and is left alone.
/// Without that, a re-cased file on a case-sensitive filesystem is invisible
/// to `exists()` at the upstream spelling and the head's copy lands beside it:
/// two files where the domain means one, written into somebody's knowledge
/// rather than reported.
///
/// The reach of that is exactly the outgoing base's key space, which is the
/// right one - it is what says this domain already had the path. An upstream
/// path that is new at this head and happens to case-collide with an untracked
/// local file is outside it, and stays a genuine second file that the next
/// detection reports as a local addition.
///
/// Merged proposals are consumed here exactly as the other two arms of
/// [`pull`] consume them, and for the same reason: a merged record left in the
/// chain blocks every repair around it ([`merged_layer_blocking_repair`]), and
/// that refusal's way out is "pull this domain first". An arm that pulls and
/// leaves the record standing turns that advice into a loop - the base commit
/// is gone upstream, so this is the arm this domain takes on every pull from
/// here on, and nothing would ever clear it.
///
/// [`PullReport::merged`] stays empty and says nothing about this: it lists
/// the paths a three-way text merge produced, and a re-baseline performs none
/// (a local file that differs is left alone as a local change). The consumed
/// proposal is reported where every other arm reports it, in
/// [`PullReport::proposals`], which carries the transition
/// [`refresh_proposals`] recorded for it before this arm was chosen.
#[allow(clippy::too_many_arguments)]
async fn rebaseline(
    provider: &dyn Provider,
    spec: &OriginSpec,
    domain_root: &Path,
    state_dir: &Path,
    mut state: OriginState,
    head: String,
    new_etag: Option<String>,
    transitions: Vec<(u64, ProposalStatus)>,
    cleanup: BranchCleanup,
) -> Result<PullReport, RemoteError> {
    let bytes = provider.tarball(spec, &head).await?;
    let (extracted, skipped_large) = extract_tarball(&bytes, spec.subpath.as_deref())?;

    // Rebuild the artifact mirror from the same fetched tree, before the base
    // is replaced, so a head that turned a decl hostile fails the re-baseline
    // with the previous mirror intact.
    refresh_artifact_mirror(state_dir, spec.subpath.as_deref(), &bytes)?;

    // Detected against the base that is about to go, since that is the map
    // from a recorded spelling to the one on disk. See this function's own
    // doc comment for why the question has to be asked that way round.
    let local = files_on_disk(domain_root, &state.files).await?;
    let mut applied = Vec::new();
    for (rel, content) in &extracted {
        let wt_path = checked_working_path(state_dir, domain_root, local.disk_path(rel))?;
        if !wt_path.exists() {
            write_pulled_file(&wt_path, content)?;
            applied.push(rel.clone());
        }
    }

    state::replace_base_tree(state_dir, &extracted)?;
    state.files = extracted
        .iter()
        .map(|(rel, content)| (rel.clone(), stamp(content)))
        .collect();
    state.lf_digests = extracted
        .iter()
        .filter_map(|(rel, content)| Some((rel.clone(), state::lf_digest(rel, content)?)))
        .collect();
    state.base_commit = head;
    state.ref_etag = new_etag;
    state.last_checked = Some(time::now());

    // Consume merged proposals in memory and adopt whatever the forge did to
    // the layers still standing above them, then persist the base replacement
    // and the consumption together in one save, so a crash cannot leave a
    // merged proposal half-consumed. The same order the moved-trunk arm uses.
    let consumed = consume_merged(&mut state);
    if !consumed.is_empty()
        && state
            .proposals
            .iter()
            .any(|p| p.status == ProposalStatus::Open)
    {
        adopt_rebased_layers(provider, spec, &mut state).await;
    }
    state.save(state_dir)?;

    // Branch cleanup once the state is durable.
    if cleanup == BranchCleanup::Run {
        retire_branches(provider, spec, &mut state, state_dir).await;
    }

    Ok(PullReport {
        up_to_date: false,
        applied,
        merged: Vec::new(),
        conflicts: Vec::new(),
        proposals: transitions,
        skipped_large,
        re_baselined: true,
    })
}

/// Refreshes the status of every open proposal against the provider, records
/// the transitions and pulls fresh review feedback onto every record still
/// open afterwards. Merged proposals are marked but not yet consumed; the
/// caller decides when to move them to history.
///
/// Returns the changed proposals as `(number, new status)` together with
/// whether any record was touched at all. The two are not the same thing: a
/// feedback refresh with no status transition still changes a record, and the
/// caller has to know that to persist it.
async fn refresh_proposals(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &mut OriginState,
) -> Result<(Vec<(u64, ProposalStatus)>, bool), RemoteError> {
    let mut transitions = Vec::new();
    for prop in state.proposals.iter_mut() {
        if prop.status != ProposalStatus::Open {
            continue;
        }
        let new_status = match provider.proposal_state(spec, prop.number).await? {
            ProposalState::Open => continue,
            ProposalState::Merged => ProposalStatus::Merged,
            ProposalState::Declined => ProposalStatus::Declined,
        };
        prop.status = new_status;
        transitions.push((prop.number, new_status));
    }

    // Feedback rides on every still-open proposal, best-effort: a failed
    // fetch keeps the previous feedback and never fails the pull.
    let mut touched = !transitions.is_empty();
    for prop in state.proposals.iter_mut() {
        if prop.status != ProposalStatus::Open {
            continue;
        }
        match provider.proposal_feedback(spec, prop.number).await {
            Ok(feedback) => {
                prop.review_state = feedback.review_state;
                let mut items = feedback.items;
                items.sort_by(|a, b| b.submitted_at.cmp(&a.submitted_at));
                items.truncate(crate::state::FEEDBACK_CAP);
                prop.feedback = items;
                prop.updated_at = Some(time::now());
                touched = true;
            }
            Err(e) => {
                tracing::debug!(
                    "feedback fetch for proposal #{} failed; keeping the previous feedback: {e}",
                    prop.number
                );
            }
        }
    }
    Ok((transitions, touched))
}

/// Builds the domain-relative upstream change set from a compare result,
/// filtering to the domain subtree and enforcing the shared-file size cap on
/// upstream content. Falls back to a whole-tree tarball diff when the compare
/// is truncated or lists more than [`MAX_COMPARE_FILES`] files.
///
/// The third element of the return is the tarball bytes the fallback path
/// fetched, `Some` when the whole-tree diff ran and `None` for a plain
/// compare, so the caller can refresh the artifact mirror from the very same
/// bytes rather than fetching a second tarball.
async fn upstream_edits(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &OriginState,
    head: &str,
    cmp: CompareResult,
) -> Result<(Vec<UpstreamEdit>, Vec<(String, u64)>, Option<Vec<u8>>), RemoteError> {
    let sub = spec.subpath.as_deref();

    let filtered: Vec<&UpstreamChange> = cmp
        .files
        .iter()
        .filter(|c| match &c.kind {
            ChangeKind::Renamed { previous } => {
                to_domain_relative(&c.path, sub).is_some()
                    || to_domain_relative(previous, sub).is_some()
            }
            _ => to_domain_relative(&c.path, sub).is_some(),
        })
        .collect();

    if cmp.truncated || filtered.len() > MAX_COMPARE_FILES {
        let (edits, skipped, bytes) =
            upstream_edits_from_tarball(provider, spec, state, head).await?;
        return Ok((edits, skipped, Some(bytes)));
    }

    let mut edits = Vec::new();
    let mut skipped_large = Vec::new();
    for change in filtered {
        match &change.kind {
            ChangeKind::Added | ChangeKind::Modified => {
                if let Some(rel) = to_domain_relative(&change.path, sub) {
                    push_blob_edit(
                        provider,
                        spec,
                        change.blob_sha.as_deref(),
                        rel,
                        &mut edits,
                        &mut skipped_large,
                    )
                    .await?;
                }
            }
            ChangeKind::Removed => {
                if let Some(rel) = to_domain_relative(&change.path, sub) {
                    edits.push(UpstreamEdit {
                        path: rel,
                        content: None,
                    });
                }
            }
            ChangeKind::Renamed { previous } => {
                // A rename is a removal of the old path and an addition of the
                // new one; either side may fall outside the subtree.
                if let Some(prev) = to_domain_relative(previous, sub) {
                    edits.push(UpstreamEdit {
                        path: prev,
                        content: None,
                    });
                }
                if let Some(rel) = to_domain_relative(&change.path, sub) {
                    push_blob_edit(
                        provider,
                        spec,
                        change.blob_sha.as_deref(),
                        rel,
                        &mut edits,
                        &mut skipped_large,
                    )
                    .await?;
                }
            }
        }
    }
    Ok((edits, skipped_large, None))
}

/// Fetches a changed file's content by blob sha and records it as an edit,
/// unless it exceeds [`MAX_SHARED_FILE_BYTES`], in which case it is reported as
/// skipped and neither written nor stamped into the base manifest.
async fn push_blob_edit(
    provider: &dyn Provider,
    spec: &OriginSpec,
    blob_sha: Option<&str>,
    rel: String,
    edits: &mut Vec<UpstreamEdit>,
    skipped_large: &mut Vec<(String, u64)>,
) -> Result<(), RemoteError> {
    let sha = blob_sha.ok_or_else(|| {
        RemoteError::api(
            0,
            format!("the origin reported a change to {rel} without a blob to fetch"),
        )
    })?;
    let content = provider.blob(spec, sha).await?;
    if content.len() as u64 > MAX_SHARED_FILE_BYTES {
        skipped_large.push((rel, content.len() as u64));
    } else {
        edits.push(UpstreamEdit {
            path: rel,
            content: Some(content),
        });
    }
    Ok(())
}

/// Builds the upstream change set by downloading the head tree and diffing it
/// against the base manifest, the fallback when a compare is truncated or too
/// large to page. Oversized entries the extractor skipped are excluded from
/// the removal set so they are not mistaken for deletions.
///
/// Returns the fetched tarball bytes alongside the change set so the caller
/// can refresh the artifact mirror from the same download.
async fn upstream_edits_from_tarball(
    provider: &dyn Provider,
    spec: &OriginSpec,
    state: &OriginState,
    head: &str,
) -> Result<(Vec<UpstreamEdit>, Vec<(String, u64)>, Vec<u8>), RemoteError> {
    let bytes = provider.tarball(spec, head).await?;
    let (extracted, skipped_large) = extract_tarball(&bytes, spec.subpath.as_deref())?;
    let skipped: BTreeSet<&str> = skipped_large.iter().map(|(p, _)| p.as_str()).collect();

    let mut edits = Vec::new();
    for (rel, content) in &extracted {
        match state.files.get(rel) {
            None => edits.push(UpstreamEdit {
                path: rel.clone(),
                content: Some(content.clone()),
            }),
            Some(base_stamp) => {
                if state::sha256_hex(content) != base_stamp.sha256 {
                    edits.push(UpstreamEdit {
                        path: rel.clone(),
                        content: Some(content.clone()),
                    });
                }
            }
        }
    }
    for rel in state.files.keys() {
        if !extracted.contains_key(rel) && !skipped.contains(rel.as_str()) {
            edits.push(UpstreamEdit {
                path: rel.clone(),
                content: None,
            });
        }
    }
    Ok((edits, skipped_large, bytes))
}

/// True when `rel` (a domain-relative path) belongs to a proposal that just
/// merged this pull and the local file's content still matches the hash the
/// proposal recorded. Such a file takes upstream unconditionally rather than
/// merging.
fn proposal_override_applies(merged: &[Proposal], rel: &str, local: Option<&[u8]>) -> bool {
    let Some(local_bytes) = local else {
        return false;
    };
    let local_sha = state::sha256_hex(local_bytes);
    merged.iter().any(|prop| {
        prop.files
            .iter()
            .any(|pf| pf.path.as_str() == rel && pf.sha256.as_deref() == Some(local_sha.as_str()))
    })
}

/// True when a [`FileMerge::Apply`] came from a real three-way text merge
/// rather than a plain take of upstream content, detected by the call shape:
/// both local and upstream present and both differing from the base (the
/// add/add and edit/edit cases the merge engine runs through `diffy`). A plain
/// take (local unchanged from base) fails this and is only "applied".
/// Whether `local`, a markdown file differing from its base copy byte for
/// byte, is that base as LF: the recorded LF digest says so, or, for a path
/// the state records no digest for, the base copy read does.
fn local_is_base_as_lf(state_dir: &Path, state: &OriginState, rel: &str, local: &[u8]) -> bool {
    let Some(stamp) = state.files.get(rel) else {
        return false;
    };
    let lf = state.lf_digests.get(rel).map(String::as_str);
    let sha = state::sha256_hex(local);
    if crate::changes::same_as_base(stamp, lf, local.len() as u64, &sha) {
        return true;
    }
    lf.is_none() && crate::changes::matches_base_as_lf(state_dir, rel, stamp, local)
}

fn is_three_way_merge(base: Option<&[u8]>, local: Option<&[u8]>, upstream: Option<&[u8]>) -> bool {
    local.is_some() && upstream.is_some() && local != base && upstream != base
}

/// The base stamp for `content`: its sha-256 digest and byte length.
fn stamp(content: &[u8]) -> BaseStamp {
    BaseStamp {
        sha256: state::sha256_hex(content),
        size: content.len() as u64,
    }
}

/// Maps a repo-relative path to its domain-relative form under `subpath`, or
/// `None` when it lies outside the subtree or names a hidden path. Mirrors
/// the prefix stripping [`crate::archive::extract_tarball`] applies, so the
/// compare and tarball paths agree on which files belong to the domain, and
/// applies the same [`crate::changes::is_excluded_path`] rule that function
/// does: a hidden or logged upstream change is dropped here, before the caller ever
/// fetches a blob for it or stamps it into
/// [`crate::state::OriginState::files`], so a compare-driven pull can never
/// disagree with a tarball-driven one about which files are hidden.
fn to_domain_relative(repo_rel: &str, subpath: Option<&str>) -> Option<String> {
    let rel = match subpath {
        None => repo_rel.to_string(),
        Some(sub) => {
            let prefix = format!("{}/", sub.trim_matches('/'));
            repo_rel.strip_prefix(&prefix).map(str::to_string)?
        }
    };
    if crate::changes::is_excluded_path(&rel) {
        return None;
    }
    Some(rel)
}

/// Maps a domain-relative path to its repo-relative form under `subpath`,
/// prefixing `subpath` back on. The inverse of `to_domain_relative`, built
/// from the exact same prefix so the two stay in agreement; a change to
/// either's stripping or prefixing rule must be made to both.
pub fn to_repo_relative(domain_rel: &str, subpath: Option<&str>) -> String {
    match subpath {
        None => domain_rel.to_string(),
        Some(sub) => format!("{}/{domain_rel}", sub.trim_matches('/')),
    }
}

/// The out-of-subtree provisioning roots a MANIFEST declares, each as
/// `(kind id, repo-relative root)`, with the repository-root escape check
/// already applied.
///
/// The decl set is read from the fetched MANIFEST's own bytes, never the
/// local working tree: the mirror is canonical upstream content arriving
/// through the same trusted pull channel as engrams, so a local-only decl a
/// user has not shared yet simply resolves to an empty mirror dir until it is
/// shared. A decl that stays inside the subtree (no `..` climb) is omitted: the
/// working tree already serves it. A decl that climbs out of the subtree has
/// its `subpath + decl.path` normalized against the repository root; one that
/// climbs past the repository root is a hard [`RemoteError::State`] naming the
/// decl, since a repo-bounded mirror is a security invariant. An unreadable or
/// unparseable MANIFEST, or one with no Provisioning section, declares no
/// roots.
fn mirror_roots(
    manifest_source: Option<&str>,
    subpath: Option<&str>,
) -> Result<Vec<(&'static str, String)>, RemoteError> {
    let Some(source) = manifest_source else {
        return Ok(Vec::new());
    };
    let Ok(engram) = parse_engram(source) else {
        return Ok(Vec::new());
    };
    let manifest = Manifest::from_engram(&engram, source);
    let Some(section) = manifest.provisioning() else {
        return Ok(Vec::new());
    };

    let mut roots = Vec::new();
    for decl in &section.decls {
        let (_, climbs) = crystalline_core::manifest::normalize_relative(&decl.path);
        if climbs == 0 {
            // In-subtree (or root-landing): the working tree serves it, exactly
            // as `resolve_source_roots` resolves it against the domain root.
            continue;
        }
        // Combine with the subtree's own repo-relative location and normalize
        // against the repository root.
        let combined = match subpath {
            Some(sub) => format!("{}/{}", sub.trim_matches('/'), decl.path),
            None => decl.path.clone(),
        };
        let (kept, climbs) = crystalline_core::manifest::normalize_relative(&combined);
        if climbs > 0 {
            return Err(RemoteError::State(format!(
                "provisioning decl `{}: {}` escapes the repository root and cannot be mirrored",
                decl.kind.id(),
                decl.path
            )));
        }
        roots.push((decl.kind.id(), kept.join("/")));
    }
    Ok(roots)
}

/// Writes the team-domain artifact mirror under `state_dir/artifacts` from a
/// tarball's bytes, driven by `manifest_source`'s out-of-subtree decls.
///
/// Each declared out-of-subtree folder is sliced out of the same tarball and
/// clear-then-written into `artifacts/<kind>`; every kind no longer declared
/// is pruned, and the whole `artifacts` directory falls away once nothing is
/// declared (a MANIFEST that dropped its Provisioning section). The escape
/// check in [`mirror_roots`] runs before any directory is touched, so a
/// hostile decl fails the whole operation with the previous mirror intact.
fn write_artifact_mirror(
    state_dir: &Path,
    subpath: Option<&str>,
    manifest_source: Option<&str>,
    tarball_bytes: &[u8],
) -> Result<(), RemoteError> {
    let roots = mirror_roots(manifest_source, subpath)?;
    let desired: BTreeSet<&str> = roots.iter().map(|(kind, _)| *kind).collect();
    for (kind_id, repo_root) in &roots {
        let (files, _skipped_large) = extract_repo_subtree(tarball_bytes, repo_root)?;
        state::replace_artifact_kind(state_dir, kind_id, &files)?;
    }
    state::prune_artifact_kinds(state_dir, &desired)?;
    Ok(())
}

/// Refreshes the artifact mirror from a fetched tarball whose MANIFEST is read
/// back out of the same bytes. The pull-side entry point where only the
/// tarball is in hand (the compare refresh, both tarball fallbacks); subscribe
/// passes its already-extracted MANIFEST straight to [`write_artifact_mirror`].
fn refresh_artifact_mirror(
    state_dir: &Path,
    subpath: Option<&str>,
    tarball_bytes: &[u8],
) -> Result<(), RemoteError> {
    let (subtree, _skipped_large) = extract_tarball(tarball_bytes, subpath)?;
    let manifest_source = subtree
        .get("MANIFEST.md")
        .and_then(|bytes| std::str::from_utf8(bytes).ok());
    write_artifact_mirror(state_dir, subpath, manifest_source, tarball_bytes)
}

/// Whether a compare result could have moved the artifact mirror, decided
/// against the base snapshot's MANIFEST decls (repo-relative, before subpath
/// filtering): true when a changed path falls under a declared out-of-subtree
/// root, or when the subtree MANIFEST itself changed (its decls may have
/// shifted, adding or dropping a mirrored folder). A base MANIFEST that
/// somehow no longer parses cleanly is treated as needing a refresh, which
/// then re-validates the fetched MANIFEST.
fn mirror_refresh_needed(
    cmp: &CompareResult,
    state_dir: &Path,
    subpath: Option<&str>,
) -> Result<bool, RemoteError> {
    let base_manifest = state::read_base_file(state_dir, "MANIFEST.md")?;
    let roots = match base_manifest
        .as_deref()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
    {
        Some(source) => match mirror_roots(Some(source), subpath) {
            Ok(roots) => roots,
            Err(_) => return Ok(true),
        },
        None => Vec::new(),
    };
    let manifest_key = to_repo_relative("MANIFEST.md", subpath);
    for change in &cmp.files {
        let mut paths = vec![change.path.as_str()];
        if let ChangeKind::Renamed { previous } = &change.kind {
            paths.push(previous.as_str());
        }
        for path in paths {
            if path == manifest_key {
                return Ok(true);
            }
            if roots.iter().any(|(_, root)| path_under_root(path, root)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether repo-relative `path` sits at or under repo-relative `root`. An
/// empty `root` (a decl resolving onto the repository root itself) covers the
/// whole tree.
fn path_under_root(path: &str, root: &str) -> bool {
    root.is_empty() || path == root || path.starts_with(&format!("{root}/"))
}

/// `edits` with every removal ahead of every write, each group in its own
/// order.
fn removals_first(edits: &[UpstreamEdit]) -> Vec<&UpstreamEdit> {
    let (removals, writes): (Vec<_>, Vec<_>) = edits.iter().partition(|e| e.content.is_none());
    removals.into_iter().chain(writes).collect()
}

/// Checks, without changing anything, that the pull can touch every file in
/// `edits`: an existing file (to overwrite or delete) opens for reading, and
/// a new file has a folder to land in that exists, lists and is not
/// read-only. The first failure stops the pull with the file named.
///
/// It also refuses to remove a file that another spelling in `base` still
/// needs: see [`check_no_shared_spelling`].
fn preflight_working_tree(
    state_dir: &Path,
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
    edits: &[UpstreamEdit],
) -> Result<(), RemoteError> {
    check_no_shared_spelling(state_dir, domain_root, base, edits)?;
    for edit in edits {
        if crystalline_core::is_index_path(&edit.path) {
            continue;
        }
        let wt_path = checked_working_path(state_dir, domain_root, &edit.path)?;
        match std::fs::symlink_metadata(&wt_path) {
            Ok(meta) => {
                if !meta.is_file() {
                    let source = std::io::Error::other(
                        "a folder or a link is where the team has a file".to_string(),
                    );
                    return Err(working_tree_error(&wt_path, source));
                }
                // Write access without truncating or creating: a read-only
                // file would fail the overwrite or the removal later.
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&wt_path)
                    .map_err(|e| working_tree_error(&wt_path, e))?;
                if edit.content.is_none() {
                    // Removing a file needs its folder to be writable.
                    check_landing_folder(&wt_path)?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if edit.content.is_some() {
                    check_landing_folder(&wt_path)?;
                }
            }
            Err(e) => return Err(working_tree_error(&wt_path, e)),
        }
    }
    Ok(())
}

/// Refuses a pull that would remove a working file another spelling still
/// needs.
///
/// The team repository can hold `notes/A.md` and `notes/a.md` at once. A
/// filesystem that ignores letter case (the macOS and Windows default) keeps
/// them as one file. When upstream removes one spelling (or renames it away)
/// and the other stays, removing the working file would remove the only copy,
/// and the next share would propose deleting the spelling that stayed.
///
/// The filesystem decides, not the platform: the pull refuses only when both
/// spellings open the same file. On a filesystem that tells letter case
/// apart they are two files, and the removal goes ahead. A spelling that is
/// not on disk shares nothing, so it never stops the pull. A spelling this
/// pull adds does not count: it is a case-only rename, and the removal runs
/// before the write (see [`removals_first`]).
fn check_no_shared_spelling(
    state_dir: &Path,
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
    edits: &[UpstreamEdit],
) -> Result<(), RemoteError> {
    let removed: BTreeSet<&str> = edits
        .iter()
        .filter(|e| e.content.is_none())
        .map(|e| e.path.as_str())
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    let mut staying: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for key in base.keys() {
        if !removed.contains(key.as_str()) {
            staying
                .entry(crystalline_core::fold_path_case(key))
                .or_default()
                .push(key);
        }
    }
    for rel in &removed {
        if crystalline_core::is_index_path(rel) {
            continue;
        }
        let Some(others) = staying.get(&crystalline_core::fold_path_case(rel)) else {
            continue;
        };
        let wt_path = checked_working_path(state_dir, domain_root, rel)?;
        for other in others {
            let other_path = checked_working_path(state_dir, domain_root, other)?;
            if same_physical_file(&wt_path, &other_path)? {
                return Err(RemoteError::Refused(format!(
                    "'{rel}' and '{other}' differ only in letter case, and this computer keeps them as one file. Crystalline will not remove it. In the team repository, give both files new names that differ in more than letter case. Do this from a computer that can hold both, then try again."
                )));
            }
        }
    }
    Ok(())
}

/// Whether `a` and `b` open one and the same file, as a filesystem that
/// ignores letter case answers for two spellings of one path. A path that is
/// not there (or has a file where a folder should be) shares nothing. Any
/// other failure names the path it came from.
fn same_physical_file(a: &Path, b: &Path) -> Result<bool, RemoteError> {
    fn handle(path: &Path) -> Result<Option<same_file::Handle>, RemoteError> {
        match same_file::Handle::from_path(path) {
            Ok(handle) => Ok(Some(handle)),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(working_tree_error(path, e)),
        }
    }
    let Some(first) = handle(a)? else {
        return Ok(false);
    };
    let Some(second) = handle(b)? else {
        return Ok(false);
    };
    Ok(first == second)
}

/// Whether the working file at `wt_path` is also the file of another base
/// path that differs from `rel` only in letter case.
fn needed_by_another_spelling(
    state_dir: &Path,
    domain_root: &Path,
    base: &BTreeMap<String, BaseStamp>,
    rel: &str,
    wt_path: &Path,
) -> Result<bool, RemoteError> {
    let folded = crystalline_core::fold_path_case(rel);
    for other in base.keys() {
        if other == rel || crystalline_core::fold_path_case(other) != folded {
            continue;
        }
        // A spelling that cannot be checked (a crafted base path, a link
        // out of the folder) fails the caller rather than answering false:
        // the caller then removes nothing, which is the safe side.
        let other_path = checked_working_path(state_dir, domain_root, other)?;
        if same_physical_file(wt_path, &other_path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The nearest existing folder above the not yet existing `path` must be a
/// folder the pull can list and write into.
fn check_landing_folder(path: &Path) -> Result<(), RemoteError> {
    for ancestor in path.ancestors().skip(1) {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => {
                // Through the link, as the write itself would go.
                let meta = std::fs::metadata(ancestor).map_err(|e| working_tree_error(path, e))?;
                if !meta.is_dir() {
                    let source =
                        std::io::Error::other(format!("'{}' is not a folder", ancestor.display()));
                    return Err(working_tree_error(path, source));
                }
                std::fs::read_dir(ancestor).map_err(|e| working_tree_error(path, e))?;
                // On Windows the read-only attribute of a folder is not a
                // write lock (system folders carry it), so only unix asks.
                if cfg!(unix) && meta.permissions().readonly() {
                    let source = std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("the folder '{}' is read-only", ancestor.display()),
                    );
                    return Err(working_tree_error(path, source));
                }
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(working_tree_error(path, e)),
        }
    }
    Ok(())
}

/// Reads a working-tree file, returning `None` when it does not exist.
fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>, RemoteError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(working_tree_error(path, e)),
    }
}

/// A working-tree failure that names `path`.
fn working_tree_error(path: &Path, source: std::io::Error) -> RemoteError {
    RemoteError::working_tree(path.display().to_string(), source)
}

/// Reads a working-tree file that must exist; a failure names the file.
fn read_working_file(path: &Path) -> Result<Vec<u8>, RemoteError> {
    std::fs::read(path).map_err(|e| working_tree_error(path, e))
}

/// Writes `content` to a working-tree file, creating parent directories.
fn write_working_file(path: &Path, content: &[u8]) -> Result<(), RemoteError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| working_tree_error(parent, e))?;
    }
    std::fs::write(path, content).map_err(|e| working_tree_error(path, e))?;
    Ok(())
}

/// Writes a file a pull, a subscribe or a resolution brings in from the
/// origin. A markdown file that is UTF-8 text lands with LF line endings, the
/// one line ending Crystalline writes, whatever the origin holds; every other
/// file lands byte for byte. So does a `.md` file the origin holds as bytes
/// that are not UTF-8: it is mirrored as it is, never repaired or refused
/// here, and `validate` reports it under `E006`. The base snapshot
/// keeps the origin's own bytes, which is what tells the next pull what the
/// origin changed.
///
/// The paths that put a recorded version back (a discard, a layer revert, a
/// base materialisation) write through [`write_working_file`] instead: their
/// whole point is to leave the file holding exactly the bytes its stamp
/// records.
fn write_pulled_file(path: &Path, content: &[u8]) -> Result<(), RemoteError> {
    let is_markdown = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    match std::str::from_utf8(content) {
        Ok(text) if is_markdown => {
            write_working_file(path, crystalline_core::to_lf(text).as_bytes())
        }
        _ => write_working_file(path, content),
    }
}

/// Removes a working-tree file; removing one already gone is not an error.
fn remove_working_file(path: &Path) -> Result<(), RemoteError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(working_tree_error(path, e)),
    }
}

/// Validates `rel` through [`crate::state`]'s path chokepoint and returns the
/// working-tree path it names under `domain_root`.
///
/// The validation is the security-critical step: [`crate::state::base_path`]
/// rejects any `rel` shaped like a traversal, an absolute path or a Windows
/// drive-prefix attempt with [`RemoteError::State`], so upstream content can
/// never steer a working-tree write outside `domain_root`. Once validated,
/// `rel` is a plain forward-slash relative path whose components are joined
/// onto `domain_root`.
fn checked_working_path(
    state_dir: &Path,
    domain_root: &Path,
    rel: &str,
) -> Result<PathBuf, RemoteError> {
    // Funnel the path through state.rs's validation; the returned base path is
    // discarded, only its acceptance of `rel` matters here.
    state::base_path(state_dir, rel)?;
    let mut path = domain_root.to_path_buf();
    for part in rel.split('/') {
        if !part.is_empty() {
            path.push(part);
        }
    }
    Ok(path)
}

/// Per-kind change entries carrying enough content for [`generate_body`] to
/// derive an engram's frontmatter title: `(domain-relative path, content)`
/// for added and modified files (the same bytes already read from disk to
/// build their blob) and `(path, base-tree content)` for deleted files
/// (their last known content, read back from the base snapshot since the
/// working copy is already gone by the time a deletion is proposed).
#[derive(Default)]
struct ChangeEntries {
    added: Vec<(String, Vec<u8>)>,
    updated: Vec<(String, Vec<u8>)>,
    deleted: Vec<(String, Option<Vec<u8>>)>,
}

/// Builds a share branch name: `crystalline/share-<slug>-<timestamp>-<hex4>`.
///
/// `slug` is [`branch_slug`] of `domain_name`. `timestamp` is the
/// current UTC time as `yymmddHHMMSS`, keeping repeated shares of the same
/// domain from colliding on the same branch name, and a 4-hex-char suffix
/// drawn from a random UUID v4 keeps two shares in the same second from
/// colliding on one branch name.
fn share_branch_name(domain_name: &str) -> String {
    let slug = branch_slug(domain_name);
    let timestamp = time::now().yymmddhhmmss();
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..4];
    format!("crystalline/share-{slug}-{timestamp}-{suffix}")
}

/// `domain_name` as part of a branch name: lowercased, with every character
/// outside `[a-z0-9-]` replaced, one for one, by `-`. A direct character map,
/// not [`crystalline_core::slugify`]'s segment-aware collapsing (consecutive
/// replaced characters are not merged into one hyphen).
///
/// GitHub's client does not percent-encode URL path segments, so a branch
/// name carrying any character outside `[a-z0-9-]` would break a proposal's
/// browser URL; the `/` of the fixed `crystalline/` prefix is safe because it
/// sits outside the sanitized segment, not inside it.
pub(crate) fn branch_slug(domain_name: &str) -> String {
    domain_name
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// `singular` when `count == 1`, else `plural`. Every noun this module
/// pluralizes ("engram"/"engrams") is regular, so nothing richer than this
/// is needed.
fn pluralize<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

/// Generates a proposal title from the change mix, by four simple,
/// deterministic rules:
///
/// - only additions -> `"Share N new engram(s) from <domain>"`
/// - only modifications -> `"Refine N engram(s) in <domain>"`
/// - no real work at all, only refreshed listings ->
///   `"Refresh N folder index(es) in <domain>"`
/// - anything else (deletions alone, or any mix of two or three kinds) ->
///   `"Share updates from <domain>"`
///
/// The counts are of real work; `indexes` is the generated directory listings
/// riding along, and it only ever decides the title when there is nothing else
/// to name. A share of two refreshed listings called "2 new engrams" would be
/// the first thing a reviewer reads and a plain falsehood.
///
/// Used as the proposal title, and (unless the caller supplies their own
/// title) the commit message too.
fn generate_title(
    added: usize,
    updated: usize,
    deleted: usize,
    indexes: usize,
    domain_name: &str,
) -> String {
    match (added > 0, updated > 0, deleted > 0) {
        (true, false, false) => format!(
            "Share {added} new {} from {domain_name}",
            pluralize(added, "engram", "engrams")
        ),
        (false, true, false) => format!(
            "Refine {updated} {} in {domain_name}",
            pluralize(updated, "engram", "engrams")
        ),
        (false, false, false) if indexes > 0 => format!(
            "Refresh {indexes} folder {} in {domain_name}",
            pluralize(indexes, "index", "indexes")
        ),
        _ => format!("Share updates from {domain_name}"),
    }
}

/// The proposal body's first line (and [`ProposeReport::summary`]):
/// `"Shares X new engram(s), refines Y engram(s) and retires Z engram(s)."`
/// with a zero-count clause omitted entirely, singular or plural chosen per
/// count, and no Oxford comma before the final "and" (see
/// [`join_clauses`]).
///
/// The counts are of real work, like [`generate_title`]'s. A share whose only
/// content is refreshed folder listings says exactly that instead of summing to
/// an empty sentence; a share that has real work in it lets the work speak and
/// leaves the listings to the file sections below.
fn generate_summary_line(added: usize, updated: usize, deleted: usize, indexes: usize) -> String {
    if added == 0 && updated == 0 && deleted == 0 && indexes > 0 {
        return format!(
            "Refreshes {indexes} folder {}.",
            pluralize(indexes, "index", "indexes")
        );
    }
    let mut clauses = Vec::new();
    if added > 0 {
        clauses.push(format!(
            "shares {added} new {}",
            pluralize(added, "engram", "engrams")
        ));
    }
    if updated > 0 {
        clauses.push(format!(
            "refines {updated} {}",
            pluralize(updated, "engram", "engrams")
        ));
    }
    if deleted > 0 {
        clauses.push(format!(
            "retires {deleted} {}",
            pluralize(deleted, "engram", "engrams")
        ));
    }
    format!("{}.", capitalize_first(&join_clauses(&clauses)))
}

/// Joins clauses with no Oxford comma: `["a"]` -> `"a"`, `["a", "b"]` ->
/// `"a and b"`, `["a", "b", "c"]` -> `"a, b and c"`.
fn join_clauses(clauses: &[String]) -> String {
    match clauses.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// Uppercases the first character of `s`, leaving the rest as is.
fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Generates a proposal body when the caller supplies no description of
/// their own: `summary`, then a bulleted list per change kind naming each
/// file by its engram title where one can be found (see [`engram_title`]),
/// ending with a plain footer line naming the domain. No AI attribution
/// anywhere: nothing here, or anywhere else in this crate, credits a tool
/// for the content.
fn generate_body(summary: &str, entries: &ChangeEntries, domain_name: &str) -> String {
    let mut body = String::new();
    body.push_str(summary);
    body.push('\n');
    append_section(
        &mut body,
        "Added",
        entries
            .added
            .iter()
            .map(|(path, content)| engram_title(path, Some(content))),
    );
    append_section(
        &mut body,
        "Modified",
        entries
            .updated
            .iter()
            .map(|(path, content)| engram_title(path, Some(content))),
    );
    append_section(
        &mut body,
        "Deleted",
        entries
            .deleted
            .iter()
            .map(|(path, content)| engram_title(path, content.as_deref())),
    );
    body.push_str(&format!("\nDomain: {domain_name}\n"));
    body
}

/// Appends a `<header>:` section listing `entries` as markdown bullets, or
/// nothing at all when `entries` is empty (a change kind with no files gets
/// no section header, rather than an empty one).
fn append_section(body: &mut String, header: &str, entries: impl Iterator<Item = String>) {
    let mut entries = entries.peekable();
    if entries.peek().is_none() {
        return;
    }
    body.push_str(&format!("\n{header}:\n"));
    for entry in entries {
        body.push_str(&format!("- {entry}\n"));
    }
}

/// The display entry for one changed file in a generated proposal body:
/// `"<title> (<path>)"` when `content` is markdown with a non-empty
/// frontmatter title, else the bare path. One fallback covers three cases at
/// once: a non-`.md` asset, content that fails to parse as an engram, and
/// content absent entirely (a deleted file whose base copy could not be
/// read back).
fn engram_title(path: &str, content: Option<&[u8]>) -> String {
    if !is_engram_path(path) {
        return path.to_string();
    }
    let title = content
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| parse_engram(text).ok())
        .map(|engram| engram.frontmatter.title)
        .filter(|title| !title.is_empty());
    match title {
        Some(title) => format!("{title} ({path})"),
        None => path.to_string(),
    }
}

/// Whether a pulled path is an engram's file: markdown outside `assets/`.
/// A `.md` under `assets/` is a skill's file, never an engram.
fn is_engram_path(path: &str) -> bool {
    path.ends_with(".md") && !crystalline_core::is_under_assets(path)
}

#[cfg(test)]
mod engram_path_tests {
    use super::{engram_title, is_engram_path};

    #[test]
    fn markdown_under_assets_is_no_engram() {
        assert!(is_engram_path("notes/a.md"));
        assert!(is_engram_path("notes/assets/a.md"));
        assert!(!is_engram_path("assets/skills/n/guide.md"));
        assert!(!is_engram_path("Assets/skills/n/guide.md"));
        assert!(!is_engram_path("notes/a.png"));
    }

    #[test]
    fn an_engram_is_named_by_its_title_and_a_skill_file_by_its_path() {
        let text = b"---\ntype: engram\ntitle: Pump\n---\n\nBody.\n";
        assert_eq!(
            engram_title("notes/pump.md", Some(text)),
            "Pump (notes/pump.md)"
        );
        assert_eq!(
            engram_title("assets/skills/n/guide.md", Some(text)),
            "assets/skills/n/guide.md"
        );
        assert_eq!(engram_title("notes/pump.md", None), "notes/pump.md");
        assert_eq!(engram_title("a.png", Some(text)), "a.png");
    }
}

/// [`crystalline_core::settle_evolve_home_claim`] over the bytes of one
/// MANIFEST, or `None` when any side is not text or nothing is to settle.
fn settled_manifest(
    base: Option<&[u8]>,
    local: Option<&[u8]>,
    upstream: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let base = match base {
        Some(bytes) => Some(std::str::from_utf8(bytes).ok()?),
        None => None,
    };
    let local = std::str::from_utf8(local?).ok()?;
    let upstream = std::str::from_utf8(upstream?).ok()?;
    crystalline_core::settle_evolve_home_claim(base, local, upstream).map(String::into_bytes)
}

/// [`merge_file`] with the one thing a pull does around it for the MANIFEST at a
/// domain's root: the evolve home is the engine's line, so when the team's copy
/// names a home and `local` holds an unshared claim of its own, the team's wins
/// without a conflict (`settled_manifest`). Any other path is plain
/// [`merge_file`]. The answer says what to do with `local`, so a settled text
/// that equals the team's is an `Apply` and not "nothing to do": the file still
/// holds the claim.
///
/// For a merge with no folder behind it, as a review draft has. The pull's own
/// loop keeps its branches, since it also has to record what it applied.
pub fn merge_with_manifest_rule(
    rel: &str,
    base: Option<&[u8]>,
    local: Option<&[u8]>,
    upstream: Option<&[u8]>,
) -> FileMerge {
    let settled = if rel == "MANIFEST.md" {
        settled_manifest(base, local, upstream)
    } else {
        None
    };
    match merge_file(base, settled.as_deref().or(local), upstream) {
        FileMerge::Converged => match settled {
            Some(bytes) if Some(bytes.as_slice()) != local => FileMerge::Apply(bytes),
            _ => FileMerge::Converged,
        },
        other => other,
    }
}

#[cfg(test)]
mod manifest_rule_tests {
    use super::*;
    use crate::merge::ConflictKind;

    const BASE: &str = "---\ntitle: Team\ntype: manifest\nstatus: active\n---\nAbout the team.\n";
    const HERS: &str = "---\ntitle: Team\ntype: manifest\nstatus: active\nevolve_home: https://hers.example\n---\nAbout the team.\n";
    const HERS_EDITED: &str = "---\ntitle: Team\ntype: manifest\nstatus: active\nevolve_home: https://hers.example\n---\nAbout the team, by her.\n";
    const TEAM: &str = "---\ntitle: Team\ntype: manifest\nstatus: active\nevolve_home: https://team.example\n---\nAbout the team.\n";
    const TEAM_SETTLED_HERS: &str = "---\ntitle: Team\ntype: manifest\nstatus: active\nevolve_home: https://team.example\n---\nAbout the team, by her.\n";

    fn rule(rel: &str, base: &str, local: &str, upstream: &str) -> FileMerge {
        merge_with_manifest_rule(
            rel,
            Some(base.as_bytes()),
            Some(local.as_bytes()),
            Some(upstream.as_bytes()),
        )
    }

    #[test]
    fn merge_with_manifest_rule_lets_the_teams_evolve_home_win() {
        // The claim is all she changed: the team's MANIFEST as it is.
        assert_eq!(
            rule("MANIFEST.md", BASE, HERS, TEAM),
            FileMerge::Apply(TEAM.as_bytes().to_vec())
        );
        // She also changed the words: those stay, the home is the team's.
        assert_eq!(
            rule("MANIFEST.md", BASE, HERS_EDITED, TEAM),
            FileMerge::Apply(TEAM_SETTLED_HERS.as_bytes().to_vec())
        );
    }

    #[test]
    fn merge_with_manifest_rule_applies_a_settled_text_that_equals_the_teams() {
        // With no base the settled text is hers with the team's home, which is
        // the team's text. Her file still holds the claim, so "nothing to do"
        // would be wrong: the answer says to write it.
        let answer = merge_with_manifest_rule(
            "MANIFEST.md",
            None,
            Some(HERS.as_bytes()),
            Some(TEAM.as_bytes()),
        );
        assert_eq!(answer, FileMerge::Apply(TEAM.as_bytes().to_vec()));
    }

    #[test]
    fn merge_with_manifest_rule_answers_as_merge_file_for_any_other_path() {
        for rel in ["notes/MANIFEST.md", "manifest.md", "plan.md"] {
            assert_eq!(
                rule(rel, BASE, HERS, TEAM),
                merge_file(
                    Some(BASE.as_bytes()),
                    Some(HERS.as_bytes()),
                    Some(TEAM.as_bytes())
                ),
                "{rel}"
            );
            assert_eq!(
                rule(rel, BASE, HERS, TEAM),
                FileMerge::Conflict(ConflictKind::EditEdit),
                "{rel}"
            );
        }
    }

    #[test]
    fn merge_with_manifest_rule_keeps_a_deliberate_move_and_the_ordinary_answers() {
        // A base that names a home: her line is a move on purpose, not a race.
        // The team moved it too, so it is an ordinary conflict.
        assert_eq!(
            rule(
                "MANIFEST.md",
                TEAM,
                HERS,
                "---\ntitle: Team\ntype: manifest\nstatus: active\nevolve_home: https://third.example\n---\nAbout the team.\n"
            ),
            FileMerge::Conflict(ConflictKind::EditEdit)
        );
        // No claim at all: the merge as it is.
        assert_eq!(
            rule("MANIFEST.md", BASE, BASE, TEAM),
            FileMerge::Apply(TEAM.as_bytes().to_vec())
        );
        // Not text: left to the merge, and never decoded with a loss.
        assert_eq!(
            merge_with_manifest_rule(
                "MANIFEST.md",
                Some(BASE.as_bytes()),
                Some(HERS.as_bytes()),
                Some(&[0xff, 0xfe])
            ),
            FileMerge::Conflict(ConflictKind::EditEdit)
        );
    }
}

#[cfg(test)]
mod share_route_tests {
    use super::*;

    fn options(
        sharing: Sharing,
        as_proposal: Option<bool>,
        proposal: Option<u64>,
    ) -> ShareOptions<'static> {
        ShareOptions {
            sharing,
            as_proposal,
            proposal,
            ..ShareOptions::default()
        }
    }

    fn with_open_proposal(mut state: OriginState) -> OriginState {
        state.proposals.push(Proposal {
            number: 7,
            url: "https://example.test/pull/7".to_string(),
            branch: "crystalline/share-7".to_string(),
            title: "Seven".to_string(),
            created_at: time::now(),
            status: ProposalStatus::Open,
            files: Vec::new(),
            head_commit: None,
            pending_head_commit: None,
            base_commit: None,
            review_state: None,
            feedback: Vec::new(),
            updated_at: None,
            author_login: None,
        });
        state
    }

    fn refused(state: OriginState) -> OriginState {
        refused_for(state, None)
    }

    fn refused_for(mut state: OriginState, login: Option<&str>) -> OriginState {
        state.record_direct_refusal(DirectRefusal {
            login: login.map(str::to_string),
            branch: "main".to_string(),
            message: "rule".to_string(),
            refused_at: time::now(),
        });
        state
    }

    fn as_login(login: &'static str, options: ShareOptions<'static>) -> ShareOptions<'static> {
        ShareOptions {
            author_login: Some(login),
            ..options
        }
    }

    /// Alice is refused and has a proposal open; Bob is neither. Bob's share
    /// tries the direct commit without a fallback, and his named number is
    /// not his to amend, so it goes direct too and meets DIRECT_NO_AMEND.
    #[test]
    fn only_the_acting_logins_refusal_and_proposal_route_a_share() {
        let mut state = refused_for(OriginState::new("acme/kb", "main"), Some("alice"));
        assert_eq!(
            share_route(
                &as_login("bob", options(Sharing::Direct, None, None)),
                &state
            ),
            ShareRoute::Direct { fall_back: false }
        );
        assert_eq!(
            share_route(
                &as_login("alice", options(Sharing::Direct, None, None)),
                &state
            ),
            ShareRoute::Direct { fall_back: true }
        );
        state = with_open_proposal(state);
        state.proposals[0].author_login = Some("alice".to_string());
        assert_eq!(
            share_route(
                &as_login("alice", options(Sharing::Direct, None, None)),
                &state
            ),
            ShareRoute::Proposal
        );
        assert_eq!(
            share_route(
                &as_login("bob", options(Sharing::Direct, None, None)),
                &state
            ),
            ShareRoute::Direct { fall_back: false }
        );
        assert_eq!(
            share_route(
                &as_login("bob", options(Sharing::Direct, None, Some(7))),
                &state
            ),
            ShareRoute::Direct { fall_back: false },
            "another login's proposal is not Bob's to amend"
        );
        // Bob refused too: his attempt does not fall back while Alice's
        // proposal is open, because a fallback opens a fresh bottom layer.
        let state = refused_for(state, Some("bob"));
        assert_eq!(
            share_route(
                &as_login("bob", options(Sharing::Direct, None, None)),
                &state
            ),
            ShareRoute::Direct { fall_back: false }
        );
    }

    /// A proposal recorded with no login (an older record, or a credential
    /// that names nobody) counts as every login's own, as before logins.
    #[test]
    fn a_proposal_with_no_recorded_login_counts_as_every_logins_own() {
        let state = refused_for(
            with_open_proposal(OriginState::new("acme/kb", "main")),
            Some("instance-gh"),
        );
        assert_eq!(
            share_route(
                &as_login("instance-gh", options(Sharing::Direct, None, None)),
                &state
            ),
            ShareRoute::Proposal
        );
        assert_eq!(
            share_route(
                &as_login("instance-gh", options(Sharing::Direct, None, Some(7))),
                &state
            ),
            ShareRoute::Proposal
        );
    }

    #[test]
    fn a_proposal_domain_always_proposes() {
        let state = refused(OriginState::new("acme/kb", "main"));
        for as_proposal in [None, Some(true), Some(false)] {
            assert_eq!(
                share_route(&options(Sharing::Proposal, as_proposal, None), &state),
                ShareRoute::Proposal,
                "{as_proposal:?}"
            );
        }
    }

    #[test]
    fn a_direct_domain_routes_by_the_flag_and_the_recorded_refusal() {
        let fresh = OriginState::new("acme/kb", "main");
        assert_eq!(
            share_route(&options(Sharing::Direct, None, None), &fresh),
            ShareRoute::Direct { fall_back: false }
        );
        assert_eq!(
            share_route(&options(Sharing::Direct, Some(true), None), &fresh),
            ShareRoute::Proposal
        );
        assert_eq!(
            share_route(
                &options(Sharing::Direct, None, None),
                &refused(fresh.clone())
            ),
            ShareRoute::Direct { fall_back: true }
        );
        assert_eq!(
            share_route(
                &options(Sharing::Direct, Some(false), None),
                &refused(fresh)
            ),
            ShareRoute::Direct { fall_back: false }
        );
    }

    #[test]
    fn an_own_open_proposal_takes_the_share_while_a_refusal_is_recorded_or_it_is_named() {
        let open = with_open_proposal(OriginState::new("acme/kb", "main"));
        assert_eq!(
            share_route(&options(Sharing::Direct, None, None), &open),
            ShareRoute::Direct { fall_back: false },
            "without a refusal, today's proposal_open answer stands"
        );
        assert_eq!(
            share_route(&options(Sharing::Direct, None, Some(7)), &open),
            ShareRoute::Proposal,
            "a named own proposal is amended, not refused"
        );
        assert_eq!(
            share_route(
                &options(Sharing::Direct, None, None),
                &refused(open.clone())
            ),
            ShareRoute::Proposal
        );
        assert_eq!(
            share_route(&options(Sharing::Direct, Some(false), Some(7)), &open),
            ShareRoute::Direct { fall_back: false },
            "direct only stays direct only"
        );
    }
}

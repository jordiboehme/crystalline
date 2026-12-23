//! An in-memory forge implementing [`Provider`], a full GitHub stand-in for
//! the lifecycle tests.
//!
//! It models a fake commit graph (commits as maps of repo-relative path to
//! bytes, with parent links), branches as name to commit id, per-branch ETags
//! that bump on every branch move, a compare computed by diffing two commit
//! snapshots, blobs addressed by their git blob sha and tarballs wrapped in the
//! single top-level directory GitHub's tarball endpoint uses. The write side
//! (`create_blob`/`create_tree`/`create_commit`/`create_branch`/
//! `create_proposal`) works for real against the same in-memory graph, so a
//! `propose` call under test produces a genuine new commit a later `pull` can
//! merge in, with every call logged (see [`MockProvider::calls`]). A settable
//! proposal registry and two fault injectors (a garbage-collected base commit
//! and a forced compare truncation) let the tests drive the reconciliation
//! and recovery paths. Nothing here reaches the network and nothing panics on
//! an injected fault.
//!
//! Stacks are modelled too, but only once a test calls
//! [`MockProvider::enable_stacks`]: until then the four stack verbs answer
//! [`RemoteError::StacksUnsupported`], the way a forge without the preview
//! does. The rules come from the 2026-08-27 live spike: a chain runs bottom
//! to top with every member's base branch equal to the previous member's
//! head branch, stack numbers come off the same counter as proposals,
//! closing a member leaves it in the stack, an extend is validated against
//! the current top member (a closed one included) and a dissolve takes the
//! stack out of the registry outright. [`MockProvider::fail_list_stacks`]
//! sits beside that switch and models the other kind of no: a probe that
//! fails rather than one that answers.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::sync::Mutex;

use crystalline_remote::RemoteError;
use crystalline_remote::provider::{
    ChangeKind, CompareResult, Feedback, FileCommit, HeadProbe, OpenProposalRef, OriginSpec,
    ProposalHandle, ProposalRequest, ProposalState, Provider, StackInfo, StackMember, TreeContent,
    TreeWrite, UpstreamChange, git_blob_sha,
};
use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};
use tar::Header;

/// The lowercase hex SHA-256 digest of `bytes`, matching the encoding the
/// crate under test uses for base stamps. Blobs are named by their git blob
/// sha ([`git_blob_sha`]), as on GitHub.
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

/// A commit in the fake graph: its full tree, links to its parents (two of
/// them for the merge commit a share-update makes after the base moved) and
/// the message it was created with (empty for a commit a test seeded).
struct Commit {
    files: BTreeMap<String, Vec<u8>>,
    parents: Vec<String>,
    message: String,
}

/// The message GitHub answers a misaligned chain with, taken verbatim from
/// the spike. Both a bad `POST /stacks` body and an `/add` that does not meet
/// the current top's head ref come back as this 422.
const STACK_CHAIN_MESSAGE: &str =
    "Pull requests must form a stack, where each PR's base ref is the previous PR's head ref";

/// The message GitHub answers a retarget of a stacked proposal with, taken
/// verbatim from the spike.
const STACK_RETARGET_MESSAGE: &str =
    "Cannot change the base branch because the pull request is part of a stack.";

/// The 422 a misaligned chain answers.
fn chain_mismatch() -> RemoteError {
    RemoteError::api(422, STACK_CHAIN_MESSAGE.to_string())
}

/// Renders proposal numbers the way the recorded stack calls carry them:
/// `[6,8]`, bottom member first, no spaces.
fn number_list(numbers: &[u64]) -> String {
    let rendered: Vec<String> = numbers.iter().map(u64::to_string).collect();
    format!("[{}]", rendered.join(","))
}

/// One stack in the registry. Only the member order is stored: each member's
/// state and head sha are read live off the proposal and branch registries
/// when a stack is reported, and whether the stack is open follows from its
/// members, so a member closing never has to touch this.
struct StoredStack {
    members: Vec<u64>,
}

#[derive(Default)]
struct Inner {
    /// Run once, by the next `create_blob`, before it stores anything: a
    /// test's hook for a write that lands while a share is uploading.
    before_create_blob: Option<Box<dyn FnOnce() + Send>>,
    /// A directory [`MockProvider::make_dir_when_refused`] creates the next
    /// time `update_branch` answers a protected-branch refusal.
    dir_on_refusal: Option<std::path::PathBuf>,
    commits: HashMap<String, Commit>,
    /// What `file_commits` lists per path, newest first.
    file_commits: HashMap<String, Vec<FileCommit>>,
    /// Every `file_commits` call as `(reference, path, page, per_page)`, in
    /// order.
    file_commits_calls: Vec<(String, String, u32, u32)>,
    branches: HashMap<String, String>,
    etags: HashMap<String, String>,
    blobs: HashMap<String, Vec<u8>>,
    proposals: HashMap<u64, ProposalState>,
    /// The request each created proposal was opened with, for tests that
    /// assert on the generated title or body without threading them through
    /// `calls`.
    proposal_requests: HashMap<u64, ProposalRequest>,
    /// The branch each proposal carries, filled by `create_proposal` and by
    /// `register_proposal_branch` for a proposal a test seeded into state
    /// without ever opening it through the provider.
    proposal_branches: HashMap<u64, String>,
    /// The feedback `proposal_feedback` reports per proposal number, set
    /// through `MockProvider::set_feedback`.
    feedback: HashMap<u64, Feedback>,
    /// Proposal numbers whose `proposal_feedback` call fails with a 500.
    feedback_failures: HashSet<u64>,
    /// Proposal numbers whose `close_proposal` call fails with a 500.
    close_failures: HashSet<u64>,
    /// Proposal numbers whose `update_proposal` call fails with a 500, which
    /// is how a test cuts a share-update in half exactly where it hurts:
    /// after the branch already moved.
    update_proposal_failures: HashSet<u64>,
    /// Whether `list_open_proposals` answers [`RemoteError::Offline`].
    open_list_fails: bool,
    /// Whether deleting a branch closes every open proposal based on it, the
    /// way GitHub does. Off by default, so the scenarios that never model it
    /// keep their exact call and state expectations.
    close_orphans: bool,
    /// Whether this forge serves stacks at all. Until
    /// `MockProvider::enable_stacks` flips it, the four stack verbs answer
    /// [`RemoteError::StacksUnsupported`].
    stacks_enabled: bool,
    /// The stack registry, keyed by stack number, bottom member first.
    stacks: BTreeMap<u64, StoredStack>,
    /// How many upcoming `extend_stack` calls answer a 409 before doing any
    /// work, modelling GitHub's concurrent-modification conflict.
    extend_conflicts: u32,
    /// Whether `create_stack` fails outright, for the link-pending path.
    create_stack_fails: bool,
    /// Whether `list_stacks` fails with a 500, a transport-shaped failure of
    /// the capability probe rather than an answer to it.
    list_stacks_fails: bool,
    /// Trees built by `create_tree`, keyed by a generated tree id: the
    /// parent commit's files with every write applied, ready for
    /// `create_commit` to snapshot into a new [`Commit`].
    trees: HashMap<String, BTreeMap<String, Vec<u8>>>,
    /// The writes each `create_tree` call carried, keyed by the same tree id,
    /// as `(path, blob sha)` pairs in call order.
    tree_writes: HashMap<String, Vec<(String, Option<String>)>>,
    /// Branches whose `update_branch` answers the forge's protected-branch
    /// refusal, by the message the rule comes back with. Set through
    /// `MockProvider::protect_branch`.
    protected: HashMap<String, String>,
    /// Branch moves armed to happen right AFTER a `branch_head` probe
    /// answers, as `(branch, commit, probe number)`. The probe number is
    /// absolute, counted per branch from this provider's first probe, and
    /// `MockProvider::move_branch_after_probe` works out which one that is.
    branch_moves: Vec<(String, String, usize)>,
    /// How many `branch_head` probes each branch has answered so far.
    probes: HashMap<String, usize>,
    gc: HashSet<String>,
    truncate: bool,
    etag_counter: u64,
    commit_counter: u64,
    tree_counter: u64,
    proposal_counter: u64,
    calls: Vec<String>,
    /// The head repository each proposal lists with. Absent means the
    /// origin's own repository, which is where `create_proposal` opens them.
    head_repos: HashMap<u64, Option<String>>,
    /// Branches whose `delete_branch` fails, sticky until healed, with the
    /// status and message the injected `Api` error carries. The branch stays.
    delete_failures: HashMap<String, (u16, String)>,
    /// Proposals the next listing shows as open whatever their state: the
    /// forge's listing lagging right after a close.
    listed_open_once: HashSet<u64>,
    /// Blob shas whose `blob` read answers a 500, set through
    /// `MockProvider::fail_blob`.
    failing_blobs: HashSet<String>,
    /// Bytes a `blob` read serves in place of the stored content, set through
    /// `MockProvider::replace_blob`. Kept apart from `blobs`, so a later
    /// `create_blob` of the same content does not undo it.
    replaced_blobs: HashMap<String, Vec<u8>>,
    /// The blob shas `blob` was asked for, in call order. Kept apart from
    /// `calls`, whose exact sequences other tests compare.
    blob_reads: Vec<String>,
}

impl Inner {
    /// Applies `writes` to `files` the way GitHub's tree API does, and
    /// returns them as `(path, blob sha)` pairs. Inline text becomes a blob
    /// whose sha this forge works out from the text itself, so a caller's
    /// own idea of that sha is never taken on trust; a blob entry must name
    /// a blob this forge holds.
    fn apply_writes(
        &mut self,
        files: &mut BTreeMap<String, Vec<u8>>,
        writes: &[TreeWrite],
    ) -> Result<Vec<(String, Option<String>)>, RemoteError> {
        let mut recorded = Vec::with_capacity(writes.len());
        for write in writes {
            match &write.write {
                TreeContent::Text { content, .. } => {
                    let sha = git_blob_sha(content.as_bytes());
                    self.blobs.insert(sha.clone(), content.as_bytes().to_vec());
                    files.insert(write.path.clone(), content.as_bytes().to_vec());
                    recorded.push((write.path.clone(), Some(sha)));
                }
                TreeContent::Blob { blob_sha } => {
                    let content = self
                        .blobs
                        .get(blob_sha)
                        .cloned()
                        .ok_or_else(|| RemoteError::api(404, format!("no blob {blob_sha}")))?;
                    files.insert(write.path.clone(), content);
                    recorded.push((write.path.clone(), Some(blob_sha.clone())));
                }
                TreeContent::Delete => {
                    files.remove(&write.path);
                    recorded.push((write.path.clone(), None));
                }
            }
        }
        Ok(recorded)
    }

    /// Whether `ancestor` is reachable from `commit` through parent links.
    fn is_ancestor(&self, ancestor: &str, commit: &str) -> bool {
        let mut stack = vec![commit.to_string()];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if id == ancestor {
                return true;
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(c) = self.commits.get(&id) {
                stack.extend(c.parents.iter().cloned());
            }
        }
        false
    }

    /// Answers a `branch_head` probe of `branch` and then applies every move
    /// armed for that probe, bumping the ETag the way `set_branch` does. The
    /// answer is fixed first, so the probe reports the head as it stood and
    /// the next caller is the one that meets the advance.
    fn count_probe_and_apply_moves(&mut self, branch: &str) {
        let count = self.probes.entry(branch.to_string()).or_insert(0);
        *count += 1;
        let count = *count;
        let due: Vec<(String, String)> = self
            .branch_moves
            .iter()
            .filter(|(name, _, nth)| name == branch && *nth == count)
            .map(|(name, commit, _)| (name.clone(), commit.clone()))
            .collect();
        self.branch_moves
            .retain(|(name, _, nth)| !(name == branch && *nth == count));
        for (name, commit) in due {
            self.etag_counter += 1;
            let etag = format!("etag{}", self.etag_counter);
            self.branches.insert(name.clone(), commit);
            self.etags.insert(name, etag);
        }
    }

    /// The branch proposal `number` carries, as `create_proposal` or
    /// `register_proposal_branch` recorded it.
    fn head_branch(&self, number: u64) -> Option<&str> {
        self.proposal_branches.get(&number).map(String::as_str)
    }

    /// The branch proposal `number` targets, as its opening request or a
    /// later retarget left it.
    fn base_branch(&self, number: u64) -> Option<&str> {
        self.proposal_requests
            .get(&number)
            .map(|req| req.base_branch.as_str())
    }

    /// Checks `numbers` chain bottom to top: each member's base branch is the
    /// previous member's head branch. `previous_head` seeds the check with
    /// the head branch a member must already sit on (the current top's, for
    /// an extend); `None` leaves the bottom member's base unchecked, which is
    /// what `POST /stacks` does - a stack may sit on any branch.
    fn validate_chain(
        &self,
        numbers: &[u64],
        previous_head: Option<&str>,
    ) -> Result<(), RemoteError> {
        let mut expected = previous_head.map(str::to_string);
        for number in numbers {
            if !self.proposals.contains_key(number) {
                return Err(RemoteError::api(404, format!("no proposal {number}")));
            }
            let base = self.base_branch(*number).unwrap_or_default();
            if let Some(want) = expected.as_deref()
                && base != want
            {
                return Err(chain_mismatch());
            }
            expected = self.head_branch(*number).map(str::to_string);
        }
        Ok(())
    }

    /// One stack as the forge reports it: the stored member order, each
    /// member's state and head sha read live, and `open` true while any
    /// member is still open (a stack whose members are all closed or merged
    /// flips shut, exactly as the spike saw).
    fn stack_info(&self, number: u64, stored: &StoredStack) -> StackInfo {
        let members: Vec<StackMember> = stored
            .members
            .iter()
            .map(|member| StackMember {
                number: *member,
                // Unreachable in practice: a member is only ever recorded
                // after `validate_chain` found its proposal.
                state: match self.proposals.get(member) {
                    Some(ProposalState::Open) => "open",
                    Some(ProposalState::Merged) => "merged",
                    Some(ProposalState::Declined) => "closed",
                    None => "unknown",
                }
                .to_string(),
                head_sha: self
                    .head_branch(*member)
                    .and_then(|branch| self.branches.get(branch))
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect();
        StackInfo {
            number,
            open: members.iter().any(|member| member.state == "open"),
            members,
        }
    }
}

/// An in-memory forge implementing [`Provider`] for the lifecycle tests.
pub struct MockProvider {
    inner: Mutex<Inner>,
}

impl Default for MockProvider {
    fn default() -> Self {
        MockProvider::new()
    }
}

impl MockProvider {
    /// A forge with no commits, branches or proposals yet.
    pub fn new() -> Self {
        MockProvider {
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Adds a commit built from repo-relative path to content pairs, links it
    /// to `parent` and returns its generated commit id. Every file's content
    /// is registered as a retrievable blob.
    pub fn add_commit(&self, files: BTreeMap<String, Vec<u8>>, parent: Option<&str>) -> String {
        let mut inner = self.inner.lock().unwrap();
        inner.commit_counter += 1;
        let id = format!("commit{}", inner.commit_counter);
        for content in files.values() {
            let sha = git_blob_sha(content);
            inner.blobs.insert(sha, content.clone());
        }
        inner.commits.insert(
            id.clone(),
            Commit {
                files,
                parents: parent.map(str::to_string).into_iter().collect(),
                message: String::new(),
            },
        );
        id
    }

    /// Makes `file_commits` answer `commits`, newest first, for `path`,
    /// whatever the reference.
    pub fn set_file_commits(&self, path: &str, commits: Vec<FileCommit>) {
        self.inner
            .lock()
            .unwrap()
            .file_commits
            .insert(path.to_string(), commits);
    }

    /// Every `file_commits` call so far as `(reference, path, page,
    /// per_page)`, in order.
    pub fn file_commits_calls(&self) -> Vec<(String, String, u32, u32)> {
        self.inner.lock().unwrap().file_commits_calls.clone()
    }

    /// Creates `path` as a directory the next time `update_branch` answers a
    /// protected-branch refusal, once. A test puts it where the next state
    /// save writes its temporary file, so that save fails after the refusal
    /// and not before it.
    pub fn make_dir_when_refused(&self, path: &std::path::Path) {
        self.inner.lock().unwrap().dir_on_refusal = Some(path.to_path_buf());
    }

    /// Makes `update_branch` on `name` answer the forge's protected-branch
    /// refusal carrying `message`, whatever commit is offered.
    pub fn protect_branch(&self, name: &str, message: &str) {
        self.inner
            .lock()
            .unwrap()
            .protected
            .insert(name.to_string(), message.to_string());
    }

    /// Lifts [`MockProvider::protect_branch`]: `update_branch` on `name` takes
    /// commits again, the way a ruleset gains a bypass entry for somebody.
    pub fn unprotect_branch(&self, name: &str) {
        self.inner.lock().unwrap().protected.remove(name);
    }

    /// Moves `branch` to `commit` right after the `nth` `branch_head` probe
    /// of that branch FOLLOWING this call (1-based), the way a colleague's
    /// push lands between a share's pull and its update.
    ///
    /// Counted from here rather than from the provider's first probe ever,
    /// because a test arms a move once its fixture stands, and the subscribe
    /// that built the fixture has already probed.
    pub fn move_branch_after_probe(&self, branch: &str, commit: &str, nth: usize) {
        let mut inner = self.inner.lock().unwrap();
        let so_far = inner.probes.get(branch).copied().unwrap_or(0);
        inner
            .branch_moves
            .push((branch.to_string(), commit.to_string(), so_far + nth));
    }

    /// The message `create_commit` was given for `commit`.
    pub fn commit_message(&self, commit: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .commits
            .get(commit)
            .map(|c| c.message.clone())
    }

    /// Points `branch` at `commit`, bumping the branch ETag so the next
    /// conditional probe reports the branch as moved.
    pub fn set_branch(&self, branch: &str, commit: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.etag_counter += 1;
        let etag = format!("etag{}", inner.etag_counter);
        inner
            .branches
            .insert(branch.to_string(), commit.to_string());
        inner.etags.insert(branch.to_string(), etag);
    }

    /// Sets the lifecycle state a later [`Provider::proposal_state`] call will
    /// report for proposal `number`.
    ///
    /// Merging one also makes the forge's own move on a stack: every member of
    /// the merged one's stack that was based on its branch now targets the
    /// branch it merged into.
    pub fn set_proposal_state(&self, number: u64, state: ProposalState) {
        let mut inner = self.inner.lock().unwrap();
        inner.proposals.insert(number, state);
        if state != ProposalState::Merged {
            return;
        }
        // The forge's own move on a stacked merge: every member of the merged
        // one's stack that was based on its branch now targets the branch it
        // merged into. A proposal outside the stack is left where it is,
        // which is the case issue 113 is about.
        let Some(merged) = inner.proposal_requests.get(&number).cloned() else {
            return;
        };
        let members: Vec<u64> = inner
            .stacks
            .values()
            .filter(|stack| stack.members.contains(&number))
            .flat_map(|stack| stack.members.clone())
            .collect();
        for member in members {
            if let Some(req) = inner.proposal_requests.get_mut(&member)
                && member != number
                && req.base_branch == merged.branch
            {
                req.base_branch = merged.base_branch.clone();
            }
        }
    }

    /// Makes `delete_branch` close every open proposal based on the deleted
    /// branch, which is what the forge does and what issue 113 was about.
    pub fn close_proposals_when_their_base_is_deleted(&self) {
        self.inner.lock().unwrap().close_orphans = true;
    }

    /// The commit `branch` currently points at, or `None` if it was never
    /// set. Lets a test fast-forward `main` onto exactly the commit a
    /// `propose` call created (simulating GitHub merging its pull request
    /// verbatim) without `ProposeReport` itself needing to expose a commit
    /// sha.
    pub fn branch_commit(&self, branch: &str) -> Option<String> {
        self.inner.lock().unwrap().branches.get(branch).cloned()
    }

    /// The request every proposal was opened with, keyed by its number, for
    /// tests asserting on the generated title or body.
    pub fn proposal_request(&self, number: u64) -> Option<ProposalRequest> {
        self.inner
            .lock()
            .unwrap()
            .proposal_requests
            .get(&number)
            .cloned()
    }

    /// The full repo-relative file tree of `commit`, for tests asserting
    /// exactly which paths a `create_tree`/`create_commit` call produced
    /// (repo-relative, subpath prefix included) and that untouched files
    /// carried over from the parent tree.
    pub fn commit_tree(&self, commit: &str) -> Option<BTreeMap<String, Vec<u8>>> {
        self.inner
            .lock()
            .unwrap()
            .commits
            .get(commit)
            .map(|c| c.files.clone())
    }

    /// The writes `create_tree` was called with for `tree`, as `(path, blob
    /// sha)` pairs in call order, a deletion carrying `None`. The resulting
    /// commit tree cannot answer this on its own: deleting a path the parent
    /// tree never held leaves no trace in the result, so only the call itself
    /// says whether a replay wrote that deletion or dropped it.
    pub fn tree_writes(&self, tree: &str) -> Option<Vec<(String, Option<String>)>> {
        self.inner.lock().unwrap().tree_writes.get(tree).cloned()
    }

    /// Marks `commit` as garbage-collected: a [`Provider::compare`] using it
    /// as the base fails with [`RemoteError::RepoNotFound`], the fault that
    /// drives the re-baseline recovery path.
    pub fn gc_commit(&self, commit: &str) {
        self.inner.lock().unwrap().gc.insert(commit.to_string());
    }

    /// Forces every subsequent [`Provider::compare`] to report truncation, so
    /// the pull falls back to a tarball diff.
    pub fn set_truncate(&self, truncate: bool) {
        self.inner.lock().unwrap().truncate = truncate;
    }

    /// The provider calls made so far, for asserting side effects like a
    /// best-effort branch delete.
    pub fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.clone()
    }

    /// The parent commits of `commit`, for asserting a merge commit's shape.
    pub fn commit_parents(&self, commit: &str) -> Option<Vec<String>> {
        self.inner
            .lock()
            .unwrap()
            .commits
            .get(commit)
            .map(|c| c.parents.clone())
    }

    /// Sets the review standing and feedback items a later
    /// [`Provider::proposal_feedback`] call reports for `number`.
    pub fn set_feedback(&self, number: u64, feedback: Feedback) {
        self.inner.lock().unwrap().feedback.insert(number, feedback);
    }

    /// Records which branch proposal `number` carries, for a proposal a test
    /// seeded straight into origin state rather than opening through the
    /// provider (so no `create_proposal` request exists to read it from).
    pub fn register_proposal_branch(&self, number: u64, branch: &str) {
        self.inner
            .lock()
            .unwrap()
            .proposal_branches
            .insert(number, branch.to_string());
    }

    /// Makes every subsequent [`Provider::list_open_proposals`] call fail with
    /// [`RemoteError::Offline`].
    pub fn fail_open_proposals(&self) {
        self.inner.lock().unwrap().open_list_fails = true;
    }

    /// Makes [`Provider::close_proposal`] fail with a 500 for `number`.
    pub fn fail_close_proposal(&self, number: u64) {
        self.inner.lock().unwrap().close_failures.insert(number);
    }

    /// Makes [`Provider::proposal_feedback`] fail with a 500 for `number`.
    pub fn fail_feedback(&self, number: u64) {
        self.inner.lock().unwrap().feedback_failures.insert(number);
    }

    /// Makes [`Provider::update_proposal`] fail with a 500 for `number`, so a
    /// share-update lands its `update_branch` and then fails - the one
    /// interruption that leaves the live branch head ahead of what the local
    /// record knows about.
    pub fn fail_update_proposal(&self, number: u64) {
        self.inner
            .lock()
            .unwrap()
            .update_proposal_failures
            .insert(number);
    }

    /// Lets [`Provider::update_proposal`] succeed again for `number`, so a
    /// test can retry the share the injected failure interrupted.
    pub fn heal_update_proposal(&self, number: u64) {
        self.inner
            .lock()
            .unwrap()
            .update_proposal_failures
            .remove(&number);
    }

    /// Opens a pull request by hand, the way a teammate would on the forge:
    /// `head` from `head_repo` (`None` for a deleted fork) into `base`, under
    /// the number given. Later proposals are numbered above it.
    pub fn open_pull_request(&self, number: u64, head: &str, head_repo: Option<&str>, base: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.proposal_counter = inner.proposal_counter.max(number);
        inner.proposals.insert(number, ProposalState::Open);
        inner.proposal_branches.insert(number, head.to_string());
        inner.proposal_requests.insert(
            number,
            ProposalRequest {
                title: format!("pull request {number}"),
                body: String::new(),
                branch: head.to_string(),
                base_branch: base.to_string(),
            },
        );
        inner
            .head_repos
            .insert(number, head_repo.map(str::to_string));
    }

    /// Makes [`Provider::delete_branch`] fail for `name` with an `Api` error
    /// of `status` and `message`, leaving the branch in place, until
    /// [`MockProvider::heal_delete_branch`].
    pub fn fail_delete_branch(&self, name: &str, status: u16, message: &str) {
        self.inner
            .lock()
            .unwrap()
            .delete_failures
            .insert(name.to_string(), (status, message.to_string()));
    }

    /// Lets [`Provider::delete_branch`] succeed again for `name`.
    pub fn heal_delete_branch(&self, name: &str) {
        self.inner.lock().unwrap().delete_failures.remove(name);
    }

    /// Removes a branch the way somebody does on the forge's own page: no
    /// call is recorded and no proposal is touched.
    pub fn delete_branch_by_hand(&self, name: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.branches.remove(name);
        inner.etags.remove(name);
    }

    /// Makes the next [`Provider::list_open_proposals`] list `number` as open
    /// whatever its state, once.
    pub fn list_as_open_once(&self, number: u64) {
        self.inner.lock().unwrap().listed_open_once.insert(number);
    }

    /// Turns this forge into one that serves stacks. Until this is called the
    /// four stack verbs answer [`RemoteError::StacksUnsupported`], so a test
    /// gets the fallback forge by default and opts into the preview.
    pub fn enable_stacks(&self) {
        self.inner.lock().unwrap().stacks_enabled = true;
    }

    /// Every stack in the registry, lowest number first.
    pub fn stacks(&self) -> Vec<StackInfo> {
        let inner = self.inner.lock().unwrap();
        inner
            .stacks
            .iter()
            .map(|(number, stored)| inner.stack_info(*number, stored))
            .collect()
    }

    /// One stack by number, or `None` once it was dissolved.
    pub fn stack(&self, number: u64) -> Option<StackInfo> {
        let inner = self.inner.lock().unwrap();
        inner
            .stacks
            .get(&number)
            .map(|stored| inner.stack_info(number, stored))
    }

    /// Makes the next `times` [`Provider::extend_stack`] calls answer a 409,
    /// GitHub's "the stack is being modified" conflict. The injector fires
    /// ahead of any validation and is spent one call at a time. The real
    /// client retries a 409 internally, so a caller driven through this mock
    /// sees a failure rather than a retry.
    pub fn fail_extend_stack_with_conflicts(&self, times: u32) {
        self.inner.lock().unwrap().extend_conflicts = times;
    }

    /// Makes every [`Provider::create_stack`] call fail with a 500, the hard
    /// failure that leaves a fresh layer shared but not linked.
    pub fn fail_create_stack(&self) {
        self.inner.lock().unwrap().create_stack_fails = true;
    }

    /// Lets [`Provider::create_stack`] succeed again, so a test can retry the
    /// link the injected failure lost.
    pub fn heal_create_stack(&self) {
        self.inner.lock().unwrap().create_stack_fails = false;
    }

    /// Makes every [`Provider::list_stacks`] call fail with a 500, whatever
    /// `enable_stacks` says. That is the shape a probe failure takes when the
    /// forge is unreachable or broken rather than simply without the preview:
    /// no verdict at all, as opposed to [`RemoteError::StacksUnsupported`].
    pub fn fail_list_stacks(&self) {
        self.inner.lock().unwrap().list_stacks_fails = true;
    }

    /// Runs `hook` once, at the start of the next `create_blob` and outside
    /// the mock's lock: a share reads and uploads its files one by one, so a
    /// hook that writes a later file lands between the share's detection and
    /// its read of that file.
    pub fn before_next_create_blob(&self, hook: impl FnOnce() + Send + 'static) {
        self.inner.lock().unwrap().before_create_blob = Some(Box::new(hook));
    }

    /// Makes every [`Provider::blob`] read of `sha` answer a 500, the way a
    /// forge that is down or a network that is gone fails a fetch.
    pub fn fail_blob(&self, sha: &str) {
        self.inner
            .lock()
            .unwrap()
            .failing_blobs
            .insert(sha.to_string());
    }

    /// Makes every [`Provider::blob`] read of `sha` answer `bytes`, content
    /// that does not hash to what was shared under that sha.
    pub fn replace_blob(&self, sha: &str, bytes: &[u8]) {
        self.inner
            .lock()
            .unwrap()
            .replaced_blobs
            .insert(sha.to_string(), bytes.to_vec());
    }

    /// The blob shas [`Provider::blob`] was asked for so far, in call order.
    pub fn blob_reads(&self) -> Vec<String> {
        self.inner.lock().unwrap().blob_reads.clone()
    }
}

#[async_trait::async_trait]
impl Provider for MockProvider {
    async fn branch_head(
        &self,
        origin: &OriginSpec,
        etag: Option<&str>,
    ) -> Result<HeadProbe, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        let commit = inner.branches.get(&origin.branch).cloned().ok_or_else(|| {
            RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            }
        })?;
        let current = inner.etags.get(&origin.branch).cloned();
        let answer = if etag.is_some() && etag == current.as_deref() {
            HeadProbe::Unchanged
        } else {
            HeadProbe::Changed {
                head: commit,
                etag: current,
            }
        };
        inner.count_probe_and_apply_moves(&origin.branch);
        Ok(answer)
    }

    async fn compare(
        &self,
        origin: &OriginSpec,
        base: &str,
        head: &str,
    ) -> Result<CompareResult, RemoteError> {
        let inner = self.inner.lock().unwrap();
        if inner.gc.contains(base) {
            return Err(RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            });
        }
        let base_files = &inner
            .commits
            .get(base)
            .ok_or_else(|| RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            })?
            .files;
        let head_files = &inner
            .commits
            .get(head)
            .ok_or_else(|| RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            })?
            .files;

        let mut files = Vec::new();
        for (path, content) in head_files {
            match base_files.get(path) {
                None => files.push(UpstreamChange {
                    path: path.clone(),
                    kind: ChangeKind::Added,
                    blob_sha: Some(git_blob_sha(content)),
                }),
                Some(old) if old != content => files.push(UpstreamChange {
                    path: path.clone(),
                    kind: ChangeKind::Modified,
                    blob_sha: Some(git_blob_sha(content)),
                }),
                Some(_) => {}
            }
        }
        for path in base_files.keys() {
            if !head_files.contains_key(path) {
                files.push(UpstreamChange {
                    path: path.clone(),
                    kind: ChangeKind::Removed,
                    blob_sha: None,
                });
            }
        }
        Ok(CompareResult {
            files,
            truncated: inner.truncate,
        })
    }

    async fn read_file(
        &self,
        _origin: &OriginSpec,
        reference: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        // A reference is a branch name or a commit id, as on the forge.
        let inner = self.inner.lock().unwrap();
        let commit = inner
            .branches
            .get(reference)
            .cloned()
            .unwrap_or_else(|| reference.to_string());
        Ok(inner
            .commits
            .get(&commit)
            .and_then(|c| c.files.get(path).cloned()))
    }

    async fn file_commits(
        &self,
        _origin: &OriginSpec,
        reference: &str,
        path: &str,
        page: u32,
        per_page: u32,
    ) -> Result<Vec<FileCommit>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner
            .file_commits_calls
            .push((reference.to_string(), path.to_string(), page, per_page));
        let skip = page.saturating_sub(1) as usize * per_page as usize;
        Ok(inner.file_commits.get(path).map_or_else(Vec::new, |all| {
            all.iter()
                .skip(skip)
                .take(per_page as usize)
                .cloned()
                .collect()
        }))
    }

    async fn blob(&self, _origin: &OriginSpec, sha: &str) -> Result<Vec<u8>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.blob_reads.push(sha.to_string());
        if inner.failing_blobs.contains(sha) {
            return Err(RemoteError::api(500, format!("blob {sha} failed")));
        }
        if let Some(bytes) = inner.replaced_blobs.get(sha) {
            return Ok(bytes.clone());
        }
        inner
            .blobs
            .get(sha)
            .cloned()
            .ok_or_else(|| RemoteError::api(404, format!("no blob {sha}")))
    }

    async fn tarball(&self, origin: &OriginSpec, commit: &str) -> Result<Vec<u8>, RemoteError> {
        let inner = self.inner.lock().unwrap();
        let c = inner
            .commits
            .get(commit)
            .ok_or_else(|| RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            })?;
        let top = format!("{}-{}", origin.repo.replace('/', "-"), commit);
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content) in &c.files {
            let mut header = Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, format!("{top}/{path}"), content.as_slice())
                .unwrap();
        }
        let tar_bytes = builder.into_inner().unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tar_bytes).unwrap();
        Ok(encoder.finish().unwrap())
    }

    async fn create_blob(
        &self,
        _origin: &OriginSpec,
        content: &[u8],
    ) -> Result<String, RemoteError> {
        let hook = self.inner.lock().unwrap().before_create_blob.take();
        if let Some(hook) = hook {
            hook();
        }
        let sha = git_blob_sha(content);
        let mut inner = self.inner.lock().unwrap();
        inner.blobs.insert(sha.clone(), content.to_vec());
        inner.calls.push(format!("create_blob:{sha}"));
        Ok(sha)
    }

    async fn create_tree(
        &self,
        origin: &OriginSpec,
        parent_commit: &str,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        // A commit, or a tree an earlier call built: GitHub's batched tree
        // writes are each built on the tree the batch before returned.
        let mut files = match inner.commits.get(parent_commit) {
            Some(commit) => commit.files.clone(),
            None => inner.trees.get(parent_commit).cloned().ok_or_else(|| {
                RemoteError::RepoNotFound {
                    repo: origin.repo.clone(),
                    answer: None,
                }
            })?,
        };
        let recorded = inner.apply_writes(&mut files, writes)?;
        inner.tree_counter += 1;
        let id = format!("tree{}", inner.tree_counter);
        inner.trees.insert(id.clone(), files);
        inner.tree_writes.insert(id.clone(), recorded);
        inner.calls.push(format!("create_tree:{id}"));
        Ok(id)
    }

    async fn create_root_tree(
        &self,
        _origin: &OriginSpec,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        let mut files = BTreeMap::new();
        let recorded = inner.apply_writes(&mut files, writes)?;
        inner.tree_counter += 1;
        let id = format!("tree{}", inner.tree_counter);
        inner.trees.insert(id.clone(), files);
        inner.tree_writes.insert(id.clone(), recorded);
        inner.calls.push(format!("create_root_tree:{id}"));
        Ok(id)
    }

    async fn create_commit(
        &self,
        origin: &OriginSpec,
        message: &str,
        tree: &str,
        parents: &[String],
    ) -> Result<String, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        let files = inner
            .trees
            .get(tree)
            .cloned()
            .ok_or_else(|| RemoteError::RepoNotFound {
                repo: origin.repo.clone(),
                answer: None,
            })?;
        inner.commit_counter += 1;
        let id = format!("commit{}", inner.commit_counter);
        inner.commits.insert(
            id.clone(),
            Commit {
                files,
                parents: parents.to_vec(),
                message: message.to_string(),
            },
        );
        inner.calls.push(format!("create_commit:{id}"));
        Ok(id)
    }

    async fn create_branch(
        &self,
        _origin: &OriginSpec,
        name: &str,
        commit: &str,
    ) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.etag_counter += 1;
        let etag = format!("etag{}", inner.etag_counter);
        inner.branches.insert(name.to_string(), commit.to_string());
        inner.etags.insert(name.to_string(), etag);
        inner.calls.push(format!("create_branch:{name}:{commit}"));
        Ok(())
    }

    async fn delete_branch(&self, origin: &OriginSpec, name: &str) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("delete_branch:{name}"));
        if let Some((status, message)) = inner.delete_failures.get(name).cloned() {
            return Err(RemoteError::api(status, message));
        }
        inner.branches.remove(name);
        inner.etags.remove(name);
        if inner.close_orphans {
            // The forge closes every open proposal based on the deleted branch,
            // and every one whose head it was, when that head is ours.
            let ours = |n: &u64| {
                inner
                    .head_repos
                    .get(n)
                    .cloned()
                    .unwrap_or_else(|| Some(origin.repo.clone()))
                    .is_some_and(|repo| repo == origin.repo)
            };
            let orphans: Vec<u64> = inner
                .proposal_requests
                .iter()
                .filter(|(n, req)| {
                    inner.proposals.get(*n) == Some(&ProposalState::Open)
                        && (req.base_branch == name || (req.branch == name && ours(n)))
                })
                .map(|(n, _)| *n)
                .collect();
            for number in orphans {
                inner.proposals.insert(number, ProposalState::Declined);
            }
        }
        Ok(())
    }

    async fn branch_ref(
        &self,
        _origin: &OriginSpec,
        name: &str,
    ) -> Result<Option<String>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("branch_ref:{name}"));
        Ok(inner.branches.get(name).cloned())
    }

    async fn update_branch(
        &self,
        _origin: &OriginSpec,
        name: &str,
        commit: &str,
        force: bool,
    ) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        // The recorded string extends the old `update_branch:{name}:{commit}`
        // with the force flag rather than rewording it, so the `starts_with`
        // assertions across lifecycle.rs keep matching. It is recorded before
        // either refusal below, so a refused update shows in `calls` too.
        inner
            .calls
            .push(format!("update_branch:{name}:{commit}:force={force}"));
        if let Some(message) = inner.protected.get(name).cloned() {
            if let Some(dir) = inner.dir_on_refusal.take() {
                std::fs::create_dir_all(&dir).unwrap();
            }
            return Err(RemoteError::BranchProtected {
                branch: name.to_string(),
                message,
            });
        }
        if !force
            && let Some(current) = inner.branches.get(name).cloned()
            && !inner.is_ancestor(&current, commit)
        {
            return Err(RemoteError::NotFastForward {
                branch: name.to_string(),
            });
        }
        inner.etag_counter += 1;
        let etag = format!("etag{}", inner.etag_counter);
        inner.branches.insert(name.to_string(), commit.to_string());
        inner.etags.insert(name.to_string(), etag);
        Ok(())
    }

    async fn update_proposal(
        &self,
        _origin: &OriginSpec,
        number: u64,
        title: Option<&str>,
        body: Option<&str>,
        base: Option<&str>,
    ) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        // Logged before the failure check, like `close_proposal`, so an
        // injected failure still leaves a trace of the attempt.
        inner.calls.push(format!("update_proposal:{number}"));
        if let Some(base) = base {
            inner
                .calls
                .push(format!("update_proposal_base:{number}:{base}"));
        }
        if inner.update_proposal_failures.contains(&number) {
            return Err(RemoteError::api(
                500,
                format!("injected update failure for {number}"),
            ));
        }
        // A stacked proposal cannot be retargeted: the repair order is
        // unstack first, then retarget. Title and body edits are unaffected.
        if base.is_some()
            && inner
                .stacks
                .values()
                .any(|stack| stack.members.contains(&number))
        {
            return Err(RemoteError::api(422, STACK_RETARGET_MESSAGE.to_string()));
        }
        if let Some(req) = inner.proposal_requests.get_mut(&number) {
            // Only what the caller supplied is applied: a retarget-only call
            // leaves the title and body exactly as they stand.
            if let Some(title) = title {
                req.title = title.to_string();
            }
            if let Some(body) = body {
                req.body = body.to_string();
            }
            if let Some(base) = base {
                req.base_branch = base.to_string();
            }
        }
        Ok(())
    }

    async fn close_proposal(&self, _origin: &OriginSpec, number: u64) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        // Logged before the failure check, like every other call here, so an
        // injected failure still leaves a trace of the attempt.
        inner.calls.push(format!("close_proposal:{number}"));
        if inner.close_failures.contains(&number) {
            return Err(RemoteError::api(
                500,
                format!("injected close failure for {number}"),
            ));
        }
        inner.proposals.insert(number, ProposalState::Declined);
        Ok(())
    }

    async fn proposal_feedback(
        &self,
        _origin: &OriginSpec,
        number: u64,
    ) -> Result<Feedback, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("proposal_feedback:{number}"));
        if inner.feedback_failures.contains(&number) {
            return Err(RemoteError::api(
                500,
                format!("injected feedback failure for {number}"),
            ));
        }
        Ok(inner.feedback.get(&number).cloned().unwrap_or_default())
    }

    async fn list_open_proposals(
        &self,
        origin: &OriginSpec,
    ) -> Result<Vec<OpenProposalRef>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push("list_open_proposals".to_string());
        if inner.open_list_fails {
            return Err(RemoteError::offline("api.github.com", "connection refused"));
        }
        let stale = std::mem::take(&mut inner.listed_open_once);
        let mut out = Vec::new();
        for (number, state) in &inner.proposals {
            if *state != ProposalState::Open && !stale.contains(number) {
                continue;
            }
            let branch = inner
                .proposal_branches
                .get(number)
                .cloned()
                .unwrap_or_default();
            let head_sha = inner.branches.get(&branch).cloned().unwrap_or_default();
            let base = inner
                .proposal_requests
                .get(number)
                .map(|r| r.base_branch.clone())
                .unwrap_or_default();
            let head_repo = inner
                .head_repos
                .get(number)
                .cloned()
                .unwrap_or_else(|| Some(origin.repo.clone()));
            out.push(OpenProposalRef {
                number: *number,
                url: format!("https://github.test/pulls/{number}"),
                branch,
                head_sha,
                base,
                head_repo,
            });
        }
        // `proposals` is a HashMap, so sort before returning: tests assert on
        // the order the caller then works through these in.
        out.sort_by_key(|p| p.number);
        Ok(out)
    }

    async fn create_proposal(
        &self,
        _origin: &OriginSpec,
        req: &ProposalRequest,
    ) -> Result<ProposalHandle, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.proposal_counter += 1;
        let number = inner.proposal_counter;
        inner.proposals.insert(number, ProposalState::Open);
        inner.proposal_requests.insert(number, req.clone());
        inner.proposal_branches.insert(number, req.branch.clone());
        inner.calls.push(format!("create_proposal:{}", req.branch));
        Ok(ProposalHandle {
            number,
            url: format!("https://github.test/pulls/{number}"),
        })
    }

    async fn proposal_state(
        &self,
        _origin: &OriginSpec,
        number: u64,
    ) -> Result<ProposalState, RemoteError> {
        self.inner
            .lock()
            .unwrap()
            .proposals
            .get(&number)
            .copied()
            .ok_or_else(|| RemoteError::api(404, format!("no proposal {number}")))
    }

    async fn list_stacks(
        &self,
        _origin: &OriginSpec,
        pull_request: Option<u64>,
    ) -> Result<Vec<StackInfo>, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        match pull_request {
            Some(number) => inner.calls.push(format!("list_stacks:{number}")),
            None => inner.calls.push("list_stacks".to_string()),
        }
        if inner.list_stacks_fails {
            return Err(RemoteError::api(
                500,
                "injected list_stacks failure".to_string(),
            ));
        }
        if !inner.stacks_enabled {
            return Err(RemoteError::StacksUnsupported);
        }
        Ok(inner
            .stacks
            .iter()
            .filter(|(_, stored)| match pull_request {
                Some(number) => stored.members.contains(&number),
                None => true,
            })
            .map(|(number, stored)| inner.stack_info(*number, stored))
            .collect())
    }

    async fn create_stack(
        &self,
        _origin: &OriginSpec,
        numbers: &[u64],
    ) -> Result<StackInfo, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner
            .calls
            .push(format!("create_stack:{}", number_list(numbers)));
        if !inner.stacks_enabled {
            return Err(RemoteError::StacksUnsupported);
        }
        if inner.create_stack_fails {
            return Err(RemoteError::api(
                500,
                "injected create_stack failure".to_string(),
            ));
        }
        inner.validate_chain(numbers, None)?;
        // Stack numbers come off the issue and pull-request sequence, so a
        // stack takes the next number the proposals would have taken.
        inner.proposal_counter += 1;
        let number = inner.proposal_counter;
        inner.stacks.insert(
            number,
            StoredStack {
                members: numbers.to_vec(),
            },
        );
        let stored = &inner.stacks[&number];
        Ok(inner.stack_info(number, stored))
    }

    async fn extend_stack(
        &self,
        _origin: &OriginSpec,
        stack: u64,
        numbers: &[u64],
    ) -> Result<StackInfo, RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner
            .calls
            .push(format!("extend_stack:{stack}:{}", number_list(numbers)));
        if !inner.stacks_enabled {
            return Err(RemoteError::StacksUnsupported);
        }
        if inner.extend_conflicts > 0 {
            inner.extend_conflicts -= 1;
            return Err(RemoteError::api(409, "Stack is being modified".to_string()));
        }
        let top = *inner
            .stacks
            .get(&stack)
            .and_then(|stored| stored.members.last())
            .ok_or_else(|| RemoteError::api(404, format!("no stack {stack}")))?;
        // A closed top blocks the extend, the way the spike saw it: GitHub
        // answers the same base-ref 422 even for a layer branched off that
        // closed member's head.
        if inner.proposals.get(&top) != Some(&ProposalState::Open) {
            return Err(chain_mismatch());
        }
        let top_head = inner.head_branch(top).map(str::to_string);
        inner.validate_chain(numbers, top_head.as_deref())?;
        if let Some(stored) = inner.stacks.get_mut(&stack) {
            stored.members.extend_from_slice(numbers);
        }
        let stored = &inner.stacks[&stack];
        Ok(inner.stack_info(stack, stored))
    }

    async fn dissolve_stack(&self, _origin: &OriginSpec, stack: u64) -> Result<(), RemoteError> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(format!("dissolve_stack:{stack}"));
        if !inner.stacks_enabled {
            return Err(RemoteError::StacksUnsupported);
        }
        // Dissolving takes the stack out of the registry entirely; the forge
        // 404s on it afterwards. The member proposals are untouched.
        inner
            .stacks
            .remove(&stack)
            .map(|_| ())
            .ok_or_else(|| RemoteError::api(404, format!("no stack {stack}")))
    }

    async fn current_user(&self) -> Result<String, RemoteError> {
        Ok("mock-user".to_string())
    }

    async fn default_branch(&self, _repo: &str) -> Result<String, RemoteError> {
        Ok("main".to_string())
    }

    fn commit_url(&self, origin: &OriginSpec, sha: &str) -> Option<String> {
        Some(format!("https://forge.test/{}/commit/{sha}", origin.repo))
    }
}

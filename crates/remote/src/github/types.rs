//! Wire shapes for the GitHub REST and Git Data APIs.
//!
//! Only the fields `GitHubProvider` actually reads or writes are modeled
//! here; every other field GitHub sends back is silently ignored by serde.

use serde::{Deserialize, Serialize};

/// `GET .../git/ref/heads/{branch}` response.
#[derive(Debug, Deserialize)]
pub(super) struct RefResponse {
    pub(super) object: RefObject,
}

#[derive(Debug, Deserialize)]
pub(super) struct RefObject {
    pub(super) sha: String,
}

/// `GET .../compare/{base}...{head}` response. `files` is absent (rather
/// than an empty array) on pages past the first, since the compare endpoint
/// only lists changed files on the first page of a paginated comparison.
#[derive(Debug, Deserialize)]
pub(super) struct CompareResponse {
    #[serde(default)]
    pub(super) files: Option<Vec<CompareFile>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CompareFile {
    pub(super) filename: String,
    pub(super) status: String,
    pub(super) sha: String,
    #[serde(default)]
    pub(super) previous_filename: Option<String>,
}

/// `GET .../git/blobs/{sha}` response.
#[derive(Debug, Deserialize)]
pub(super) struct BlobResponse {
    pub(super) content: String,
}

/// `POST .../git/blobs` request body.
#[derive(Debug, Serialize)]
pub(super) struct CreateBlobRequest {
    pub(super) content: String,
    pub(super) encoding: &'static str,
}

/// Response shape shared by every endpoint that returns just a new sha:
/// creating a blob, a tree or a commit.
#[derive(Debug, Deserialize)]
pub(super) struct ShaResponse {
    pub(super) sha: String,
}

/// `GET .../git/commits/{sha}` response, read only to resolve the base tree
/// for [`super::GitHubProvider::create_tree`].
#[derive(Debug, Deserialize)]
pub(super) struct CommitResponse {
    pub(super) tree: TreeRef,
}

#[derive(Debug, Deserialize)]
pub(super) struct TreeRef {
    pub(super) sha: String,
}

/// `POST .../git/trees` request body.
#[derive(Debug, Serialize)]
pub(super) struct CreateTreeRequest {
    /// The tree the writes apply to; `None` starts from an empty tree (a
    /// root tree), and the key is then left out of the body.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) base_tree: Option<String>,
    pub(super) tree: Vec<TreeEntryRequest>,
}

/// One entry of a tree write, in one of three shapes. `sha: Some(Some(_))`
/// points `path` at a blob GitHub holds. `sha: Some(None)` serializes as
/// `"sha": null`, which is how the Git Data API deletes `path`. An entry
/// with `content` carries the file's text inline, and GitHub creates the
/// blob itself; it must leave `sha` out (`None`), since a `"sha": null`
/// beside it would delete the path instead.
#[derive(Debug, Serialize)]
pub(super) struct TreeEntryRequest {
    pub(super) path: String,
    pub(super) mode: &'static str,
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) sha: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) content: Option<String>,
}

/// `POST .../git/commits` request body. `author` and `committer` are left
/// out unless set, so GitHub records the authenticated identity for both.
#[derive(Debug, Serialize)]
pub(super) struct CreateCommitRequest {
    pub(super) message: String,
    pub(super) tree: String,
    pub(super) parents: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) author: Option<GitActor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) committer: Option<GitActor>,
}

/// The `author` or `committer` of a `POST .../git/commits`. The date is left
/// out, so GitHub stamps the time of the request.
#[derive(Debug, Serialize)]
pub(super) struct GitActor {
    pub(super) name: String,
    pub(super) email: String,
}

/// `POST .../git/refs` request body.
#[derive(Debug, Serialize)]
pub(super) struct CreateRefRequest {
    #[serde(rename = "ref")]
    pub(super) reference: String,
    pub(super) sha: String,
}

/// `POST .../pulls` request body.
#[derive(Debug, Serialize)]
pub(super) struct CreateProposalRequest {
    pub(super) title: String,
    pub(super) body: String,
    pub(super) head: String,
    pub(super) base: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateProposalResponse {
    pub(super) number: u64,
    pub(super) html_url: String,
}

/// `GET .../pulls/{number}` response, trimmed to the fields that determine
/// [`crate::provider::ProposalState`].
#[derive(Debug, Deserialize)]
pub(super) struct ProposalStateResponse {
    pub(super) state: String,
    #[serde(default)]
    pub(super) merged: Option<bool>,
    #[serde(default)]
    pub(super) merged_at: Option<String>,
}

/// `GET /user` response.
#[derive(Debug, Deserialize)]
pub(super) struct CurrentUserResponse {
    pub(super) login: String,
}

/// `GET /repos/{owner}/{repo}` response, trimmed to the one field read.
#[derive(Debug, Deserialize)]
pub(super) struct RepoResponse {
    pub(super) default_branch: String,
}

/// `PATCH .../git/refs/heads/{name}` request body. `force` is false for a
/// share-update, which fast-forwards a branch only this machine writes, and
/// true for a layer branch rewritten on top of a moved base.
#[derive(Debug, Serialize)]
pub(super) struct UpdateRefRequest {
    pub(super) sha: String,
    pub(super) force: bool,
}

/// `PATCH .../pulls/{number}` request body. Every field is omitted entirely
/// (never sent null) unless the caller supplied one, so a retarget carries
/// the base alone and leaves the title and body as they stand.
#[derive(Debug, Serialize)]
pub(super) struct UpdateProposalRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) base: Option<String>,
}

/// `PATCH .../pulls/{number}` request body for a withdraw.
#[derive(Debug, Serialize)]
pub(super) struct CloseProposalRequest {
    pub(super) state: &'static str,
}

#[derive(Debug, Deserialize)]
pub(super) struct UserRef {
    pub(super) login: String,
}

/// `GET .../commits` entry, trimmed to what a file's history shows.
#[derive(Debug, Deserialize)]
pub(super) struct CommitListItem {
    pub(super) sha: String,
    pub(super) commit: CommitDetail,
    /// The GitHub account linked to the git author: `null` or `{}` when
    /// GitHub links none.
    #[serde(default)]
    pub(super) author: Option<CommitAccount>,
}

/// The git commit inside a [`CommitListItem`].
#[derive(Debug, Deserialize)]
pub(super) struct CommitDetail {
    #[serde(default)]
    pub(super) author: Option<CommitSignature>,
    pub(super) message: String,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CommitSignature {
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) date: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CommitAccount {
    #[serde(default)]
    pub(super) login: Option<String>,
}

/// `GET .../pulls/{number}/reviews` entry.
#[derive(Debug, Deserialize)]
pub(super) struct ReviewResponse {
    #[serde(default)]
    pub(super) user: Option<UserRef>,
    pub(super) state: String,
    #[serde(default)]
    pub(super) body: Option<String>,
    #[serde(default)]
    pub(super) submitted_at: Option<String>,
}

/// `GET .../pulls/{number}/comments` entry (an inline review comment).
#[derive(Debug, Deserialize)]
pub(super) struct ReviewCommentResponse {
    #[serde(default)]
    pub(super) user: Option<UserRef>,
    pub(super) body: String,
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) line: Option<u64>,
    #[serde(default)]
    pub(super) created_at: Option<String>,
}

/// `GET .../issues/{number}/comments` entry (a conversation comment).
#[derive(Debug, Deserialize)]
pub(super) struct IssueCommentResponse {
    #[serde(default)]
    pub(super) user: Option<UserRef>,
    pub(super) body: String,
    #[serde(default)]
    pub(super) created_at: Option<String>,
}

/// `GET .../pulls?state=open` entry, trimmed to its address and the head and
/// base refs.
#[derive(Debug, Deserialize)]
pub(super) struct OpenProposalListItem {
    pub(super) number: u64,
    pub(super) html_url: String,
    pub(super) head: HeadRef,
    pub(super) base: BaseRef,
}

/// The branch a listed pull request targets. Required: a row without one
/// must fail the listing rather than read as based on nothing.
#[derive(Debug, Deserialize)]
pub(super) struct BaseRef {
    #[serde(rename = "ref")]
    pub(super) reference: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct HeadRef {
    #[serde(rename = "ref")]
    pub(super) reference: String,
    pub(super) sha: String,
    /// The head's repository. Null for a deleted fork, and read as absent
    /// when the key is missing.
    #[serde(default)]
    pub(super) repo: Option<HeadRepo>,
}

#[derive(Debug, Deserialize)]
pub(super) struct HeadRepo {
    pub(super) full_name: String,
}

/// `POST .../stacks` and `POST .../stacks/{number}/add` request body: the
/// proposals to group, bottom layer first.
#[derive(Debug, Serialize)]
pub(super) struct StackWriteRequest {
    pub(super) pull_requests: Vec<u64>,
}

/// One stack as `GET .../stacks`, `POST .../stacks` and
/// `POST .../stacks/{number}/add` all report it. `pull_requests` defaults to
/// empty rather than being required: a stack whose members have all gone is
/// still a well-formed answer.
#[derive(Debug, Deserialize)]
pub(super) struct StackResponse {
    pub(super) number: u64,
    pub(super) open: bool,
    #[serde(default)]
    pub(super) pull_requests: Vec<StackMemberResponse>,
}

/// One member of a stack, in stack order.
#[derive(Debug, Deserialize)]
pub(super) struct StackMemberResponse {
    pub(super) number: u64,
    pub(super) state: String,
    pub(super) head: StackMemberHead,
}

#[derive(Debug, Deserialize)]
pub(super) struct StackMemberHead {
    pub(super) sha: String,
}

/// The `message` field GitHub includes on most JSON error bodies.
#[derive(Debug, Default, Deserialize)]
pub(super) struct ErrorBody {
    #[serde(default)]
    pub(super) message: Option<String>,
}

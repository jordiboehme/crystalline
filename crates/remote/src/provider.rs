//! The forge-neutral provider trait and its wire types.
//!
//! [`Provider`] is the seam between the merge engine and orchestration in
//! this crate and a concrete forge client. `GitHubProvider` (a later task) is
//! the only implementation today, built over the GitHub REST and Git Data
//! APIs; another forge could implement this same trait without touching the
//! merge engine, the origin state or the service layer at all.

use serde::{Deserialize, Serialize};

use crate::error::RemoteError;

/// A resolved origin: which repository, subfolder and branch a domain syncs
/// with. Built from a domain's [`crystalline_core::config::OriginConfig`],
/// with `branch` already defaulted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginSpec {
    /// The repository, `owner/name`.
    pub repo: String,
    /// The subfolder within the repository that is the domain root, or
    /// `None` for the repository root.
    pub subpath: Option<String>,
    /// The branch this domain tracks.
    pub branch: String,
}

/// The result of a conditional check for whether a branch has moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeadProbe {
    /// The branch head has not moved since the last check (a conditional
    /// request answered 304, or the reported head still equals the base).
    Unchanged,
    /// The branch head has moved.
    Changed {
        /// The new head commit sha.
        head: String,
        /// The response ETag, if the provider returned one, to use as the
        /// conditional value on the next check.
        etag: Option<String>,
    },
}

/// How a single file changed between two commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    /// The file is new upstream.
    Added,
    /// The file's content changed upstream.
    Modified,
    /// The file was deleted upstream.
    Removed,
    /// The file was renamed upstream.
    Renamed {
        /// The file's previous repo-relative path.
        previous: String,
    },
}

/// One file changed upstream between two commits. Paths are repo-relative.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamChange {
    /// The file's repo-relative path (its current path for a rename).
    pub path: String,
    /// How the file changed.
    pub kind: ChangeKind,
    /// The blob sha of the new content, absent for a removal.
    pub blob_sha: Option<String>,
}

/// The result of comparing two commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareResult {
    /// The files that changed.
    pub files: Vec<UpstreamChange>,
    /// Whether the provider truncated the file list because the comparison
    /// covers too many files to list in full. Callers fall back to a
    /// tarball diff against the base snapshot in that case.
    pub truncated: bool,
}

/// A tree entry for a proposed commit: one path and what happens to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeWrite {
    /// The repo-relative path being written or deleted.
    pub path: String,
    /// What the tree holds at `path` afterwards.
    pub write: TreeContent,
}

/// What a [`TreeWrite`] puts at its path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TreeContent {
    /// UTF-8 text that travels inline in the tree write, so no blob upload
    /// is needed. `blob_sha` is the sha the forge gives that text
    /// ([`git_blob_sha`]), worked out here so a share can record it before
    /// the forge answers.
    Text {
        /// The file's text.
        content: String,
        /// The git blob sha of `content`.
        blob_sha: String,
    },
    /// A blob the forge already holds: one uploaded with
    /// [`Provider::create_blob`] or one a share recorded earlier.
    Blob {
        /// The blob's sha.
        blob_sha: String,
    },
    /// Removes the path from the tree.
    Delete,
}

impl TreeContent {
    /// The blob sha the path holds afterwards, `None` for a deletion.
    pub fn blob_sha(&self) -> Option<&str> {
        match self {
            TreeContent::Text { blob_sha, .. } | TreeContent::Blob { blob_sha } => Some(blob_sha),
            TreeContent::Delete => None,
        }
    }
}

/// The git blob sha of `bytes`: the SHA-1 of `"blob {len}\0"` followed by
/// the bytes, in lower-case hex. It is the sha a forge gives a file with
/// this content, whether it came as a blob upload or inline in a tree.
pub fn git_blob_sha(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {}\0", bytes.len()).as_bytes());
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// A request to open a review proposal (a GitHub pull request) for a share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalRequest {
    /// The proposal title.
    pub title: String,
    /// The proposal description body.
    pub body: String,
    /// The branch carrying the proposed commits.
    pub branch: String,
    /// The branch the proposal targets.
    pub base_branch: String,
}

/// A reference to a created proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalHandle {
    /// The proposal number.
    pub number: u64,
    /// The web URL a human reviews the proposal at.
    pub url: String,
}

/// One proposal inside a stack, as the forge reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackMember {
    /// The proposal number.
    pub number: u64,
    /// The proposal's state as the forge spells it, for example `"open"`.
    pub state: String,
    /// The commit that member's branch currently points at.
    pub head_sha: String,
}

/// A stack of proposals: an ordered group the forge reviews and merges as a
/// chain, bottom layer first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackInfo {
    /// The stack's own number on the forge.
    pub number: u64,
    /// Whether the stack is still open.
    pub open: bool,
    /// The stack's members, bottom layer first.
    pub members: Vec<StackMember>,
}

/// The lifecycle state of a proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposalState {
    /// Still open for review.
    Open,
    /// Merged into the base branch.
    Merged,
    /// Closed without merging.
    Declined,
}

/// A proposal's review standing plus its flattened feedback items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Feedback {
    /// "approved", "changes_requested" or "commented"; None when no review
    /// exists.
    pub review_state: Option<String>,
    /// Every review body, inline review comment and conversation comment on
    /// the proposal, flattened into one list.
    pub items: Vec<crate::state::FeedbackItem>,
}

/// One open proposal as the forge lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenProposalRef {
    /// The proposal number.
    pub number: u64,
    /// The web URL a human reviews the proposal at.
    pub url: String,
    /// The branch carrying the proposed commits.
    pub branch: String,
    /// The commit that branch currently points at.
    pub head_sha: String,
    /// The branch the proposal targets, the one it merges into. What a branch
    /// cleanup reads to find every pull request standing on a branch it is
    /// about to delete.
    pub base: String,
    /// The repository the proposal's head branch lives in, as `owner/name`,
    /// or `None` when the forge names none (a deleted fork). A branch cleanup
    /// only counts a head from the origin's own repository: a fork's branch
    /// of the same name is not touched by deleting ours.
    #[serde(default)]
    pub head_repo: Option<String>,
}

/// One commit that touched a file, as [`Provider::file_commits`] lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCommit {
    /// The commit sha.
    pub sha: String,
    /// The author date as the forge sends it, empty when it sends none.
    pub at: String,
    /// The git author's name.
    pub author_name: Option<String>,
    /// The login of the forge account linked to the author, `None` when the
    /// forge links none.
    pub author_login: Option<String>,
    /// The whole commit message.
    pub message: String,
}

/// Forge-neutral access to the operations Crystalline needs to collaborate
/// over a repository: reading commits, blobs and trees, writing new commits
/// and branches and opening or checking review proposals.
#[async_trait::async_trait]
pub trait Provider: Send + Sync {
    /// Checks whether `origin`'s branch head has moved, conditional on `etag`
    /// when the provider supports it.
    async fn branch_head(
        &self,
        origin: &OriginSpec,
        etag: Option<&str>,
    ) -> Result<HeadProbe, RemoteError>;

    /// Lists the files that changed between `base` and `head`.
    async fn compare(
        &self,
        origin: &OriginSpec,
        base: &str,
        head: &str,
    ) -> Result<CompareResult, RemoteError>;

    /// Fetches the raw content of a blob by sha.
    async fn blob(&self, origin: &OriginSpec, sha: &str) -> Result<Vec<u8>, RemoteError>;

    /// The bytes of one file at `path` (relative to the repository root; the
    /// caller joins the origin's subpath) on `reference` (a branch or a commit
    /// sha), or `None` when no such file exists there.
    ///
    /// One small read, for a caller that needs a single file before it
    /// decides anything - the MANIFEST a connect takes the domain's name from
    /// - and would otherwise have to download the whole tarball first. Like
    /// [`Provider::branch_ref`], a missing answer is `None` whatever the
    /// cause, so it is never the sole basis for "the repository is fine".
    async fn read_file(
        &self,
        origin: &OriginSpec,
        reference: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, RemoteError>;

    /// One page of the commits that touched `path` (relative to the
    /// repository root; the caller joins the origin's subpath), starting at
    /// `reference` (a branch or a commit sha), newest first. `page` counts
    /// from 1 and the forge caps `per_page` (GitHub at 100). One forge call.
    /// The list does not say which commit deleted a file.
    ///
    /// A path no commit touched is an empty list, not an error. An unknown
    /// `reference` or an empty repository is an error. The default refuses,
    /// so a forge that cannot list commits says so instead of answering an
    /// empty history.
    async fn file_commits(
        &self,
        origin: &OriginSpec,
        reference: &str,
        path: &str,
        page: u32,
        per_page: u32,
    ) -> Result<Vec<FileCommit>, RemoteError> {
        let _ = (origin, reference, path, page, per_page);
        Err(RemoteError::Refused(
            "this forge cannot list the commits of a file".to_string(),
        ))
    }

    /// The tar.gz archive of the repository at a commit, as raw bytes.
    async fn tarball(&self, origin: &OriginSpec, commit: &str) -> Result<Vec<u8>, RemoteError>;

    /// Uploads content as a new blob, returns its sha.
    async fn create_blob(&self, origin: &OriginSpec, content: &[u8])
    -> Result<String, RemoteError>;

    /// Creates a tree on top of `parent_commit`'s tree from the given writes,
    /// returns the new tree sha.
    async fn create_tree(
        &self,
        origin: &OriginSpec,
        parent_commit: &str,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError>;

    /// Creates a tree holding only `writes`, on no base: the first commit of
    /// a branch that must share nothing with the tracked one. The default
    /// refuses, so a forge that cannot do it says so instead of basing the
    /// tree on something else.
    async fn create_root_tree(
        &self,
        origin: &OriginSpec,
        writes: &[TreeWrite],
    ) -> Result<String, RemoteError> {
        let _ = (origin, writes);
        Err(RemoteError::Refused(
            "this forge cannot start a branch from an empty tree".to_string(),
        ))
    }

    /// Creates a commit with the given tree and parents, returns its sha.
    /// One parent for an ordinary share commit, two for the merge commit a
    /// share-update makes after the base advanced; order matters, the branch
    /// head first.
    async fn create_commit(
        &self,
        origin: &OriginSpec,
        message: &str,
        tree: &str,
        parents: &[String],
    ) -> Result<String, RemoteError>;

    /// Creates a branch pointing at `commit`.
    async fn create_branch(
        &self,
        origin: &OriginSpec,
        name: &str,
        commit: &str,
    ) -> Result<(), RemoteError>;

    /// Deletes a branch. An error does not say the branch is still there; a
    /// caller that needs to know probes with `branch_ref`.
    async fn delete_branch(&self, origin: &OriginSpec, name: &str) -> Result<(), RemoteError>;

    /// The commit an arbitrary branch points at, or `None` when the branch
    /// does not exist. Unlike [`Provider::branch_head`] this reads any branch
    /// rather than only the tracked one, and reports a missing branch as an
    /// answer rather than as a repository problem. That widening cuts both
    /// ways: a repository that is gone, renamed or no longer readable with
    /// this token answers `None` too, so `None` means "no branch found here"
    /// and never on its own means "the repository is fine and the branch was
    /// deleted". Callers must not make it the sole basis for a success
    /// verdict.
    async fn branch_ref(
        &self,
        origin: &OriginSpec,
        name: &str,
    ) -> Result<Option<String>, RemoteError>;

    /// Moves an existing branch to `commit`. `force` allows a move that is not
    /// a fast-forward, which a layer branch needs when the layers below it
    /// moved and its commits were rewritten on top of the new base.
    async fn update_branch(
        &self,
        origin: &OriginSpec,
        name: &str,
        commit: &str,
        force: bool,
    ) -> Result<(), RemoteError>;

    /// The web address a person opens a commit at, or `None` on a forge with
    /// no browser page for one. Pure: no network is reached. Defaults to
    /// `None` so a provider with no page to name needs no line; the GitHub
    /// provider derives it from its API base.
    fn commit_url(&self, _origin: &OriginSpec, _sha: &str) -> Option<String> {
        None
    }

    /// Rewrites the parts of an open proposal the caller supplies: its title,
    /// its body and the branch it targets. Every field is optional and an
    /// absent one is left untouched, so a retarget can move the base without
    /// overwriting a body a reviewer is reading.
    async fn update_proposal(
        &self,
        origin: &OriginSpec,
        number: u64,
        title: Option<&str>,
        body: Option<&str>,
        base: Option<&str>,
    ) -> Result<(), RemoteError>;

    /// Closes a proposal without merging it.
    async fn close_proposal(&self, origin: &OriginSpec, number: u64) -> Result<(), RemoteError>;

    /// The review standing and every piece of feedback on a proposal.
    async fn proposal_feedback(
        &self,
        origin: &OriginSpec,
        number: u64,
    ) -> Result<Feedback, RemoteError>;

    /// Every proposal still open on the repository, with the branch and head
    /// commit each one carries.
    async fn list_open_proposals(
        &self,
        origin: &OriginSpec,
    ) -> Result<Vec<OpenProposalRef>, RemoteError>;

    /// Opens a review proposal.
    async fn create_proposal(
        &self,
        origin: &OriginSpec,
        req: &ProposalRequest,
    ) -> Result<ProposalHandle, RemoteError>;

    /// Checks the current lifecycle state of a proposal.
    async fn proposal_state(
        &self,
        origin: &OriginSpec,
        number: u64,
    ) -> Result<ProposalState, RemoteError>;

    /// The authenticated user's login, used to report who is connected.
    async fn current_user(&self) -> Result<String, RemoteError>;

    /// The branch the repository `repo` (`owner/name`) calls its default, the
    /// one a team domain tracks when nobody named a branch. Required, with no
    /// default body on purpose: a wrapper that forgot to delegate it would
    /// otherwise answer for a forge it has never asked.
    async fn default_branch(&self, repo: &str) -> Result<String, RemoteError>;

    // The stack verbs below all default to `StacksUnsupported`. Stacking is a
    // forge capability rather than a part of the collaboration contract: a
    // provider that cannot stack proposals implements none of these and its
    // shares keep using a single living proposal.

    /// Every stack on the repository, or just the ones `pull_request` belongs
    /// to when a proposal number is given.
    async fn list_stacks(
        &self,
        origin: &OriginSpec,
        pull_request: Option<u64>,
    ) -> Result<Vec<StackInfo>, RemoteError> {
        let _ = (origin, pull_request);
        Err(RemoteError::StacksUnsupported)
    }

    /// Groups the given proposals into a new stack, bottom layer first.
    async fn create_stack(
        &self,
        origin: &OriginSpec,
        pull_requests: &[u64],
    ) -> Result<StackInfo, RemoteError> {
        let _ = (origin, pull_requests);
        Err(RemoteError::StacksUnsupported)
    }

    /// Adds the given proposals on top of an existing stack.
    async fn extend_stack(
        &self,
        origin: &OriginSpec,
        stack_number: u64,
        pull_requests: &[u64],
    ) -> Result<StackInfo, RemoteError> {
        let _ = (origin, stack_number, pull_requests);
        Err(RemoteError::StacksUnsupported)
    }

    /// Breaks a stack up again, leaving its members as ordinary proposals.
    async fn dissolve_stack(
        &self,
        origin: &OriginSpec,
        stack_number: u64,
    ) -> Result<(), RemoteError> {
        let _ = (origin, stack_number);
        Err(RemoteError::StacksUnsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal `Provider` that always fails, used only to prove the trait
    /// is object-safe and usable behind `Box<dyn Provider>` as callers will
    /// need once a real client and a test double exist.
    struct AlwaysOffline;

    #[async_trait::async_trait]
    impl Provider for AlwaysOffline {
        async fn branch_head(
            &self,
            _origin: &OriginSpec,
            _etag: Option<&str>,
        ) -> Result<HeadProbe, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn compare(
            &self,
            _origin: &OriginSpec,
            _base: &str,
            _head: &str,
        ) -> Result<CompareResult, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn blob(&self, _origin: &OriginSpec, _sha: &str) -> Result<Vec<u8>, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn read_file(
            &self,
            _origin: &OriginSpec,
            _reference: &str,
            _path: &str,
        ) -> Result<Option<Vec<u8>>, RemoteError> {
            Ok(None)
        }

        async fn tarball(
            &self,
            _origin: &OriginSpec,
            _commit: &str,
        ) -> Result<Vec<u8>, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn create_blob(
            &self,
            _origin: &OriginSpec,
            _content: &[u8],
        ) -> Result<String, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn create_tree(
            &self,
            _origin: &OriginSpec,
            _parent_commit: &str,
            _writes: &[TreeWrite],
        ) -> Result<String, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn create_commit(
            &self,
            _origin: &OriginSpec,
            _message: &str,
            _tree: &str,
            _parents: &[String],
        ) -> Result<String, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn create_branch(
            &self,
            _origin: &OriginSpec,
            _name: &str,
            _commit: &str,
        ) -> Result<(), RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn delete_branch(
            &self,
            _origin: &OriginSpec,
            _name: &str,
        ) -> Result<(), RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn branch_ref(
            &self,
            _origin: &OriginSpec,
            _name: &str,
        ) -> Result<Option<String>, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn update_branch(
            &self,
            _origin: &OriginSpec,
            _name: &str,
            _commit: &str,
            _force: bool,
        ) -> Result<(), RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn update_proposal(
            &self,
            _origin: &OriginSpec,
            _number: u64,
            _title: Option<&str>,
            _body: Option<&str>,
            _base: Option<&str>,
        ) -> Result<(), RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn close_proposal(
            &self,
            _origin: &OriginSpec,
            _number: u64,
        ) -> Result<(), RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn proposal_feedback(
            &self,
            _origin: &OriginSpec,
            _number: u64,
        ) -> Result<Feedback, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn list_open_proposals(
            &self,
            _origin: &OriginSpec,
        ) -> Result<Vec<OpenProposalRef>, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn create_proposal(
            &self,
            _origin: &OriginSpec,
            _req: &ProposalRequest,
        ) -> Result<ProposalHandle, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn proposal_state(
            &self,
            _origin: &OriginSpec,
            _number: u64,
        ) -> Result<ProposalState, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn current_user(&self) -> Result<String, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }

        async fn default_branch(&self, _repo: &str) -> Result<String, RemoteError> {
            Err(RemoteError::offline("api.github.com", "connection refused"))
        }
    }

    fn sample_origin() -> OriginSpec {
        OriginSpec {
            repo: "acme/brand-knowledge".to_string(),
            subpath: Some("knowledge".to_string()),
            branch: "main".to_string(),
        }
    }

    #[test]
    fn provider_is_object_safe_behind_a_trait_object() {
        // This proves object safety at the type level: `dyn Provider`
        // compiles and calling through it returns a boxed future without
        // needing one polled. Polling behavior is exercised by the GitHub
        // client's own tests.
        let provider: Box<dyn Provider> = Box::new(AlwaysOffline);
        let origin = sample_origin();
        let _pending_branch_head = provider.branch_head(&origin, None);
        let _pending_current_user = provider.current_user();
    }

    #[tokio::test]
    async fn a_forge_without_a_commit_list_refuses_instead_of_answering_nothing() {
        let origin = OriginSpec {
            repo: "acme/kb".to_string(),
            subpath: None,
            branch: "main".to_string(),
        };
        let err = AlwaysOffline
            .file_commits(&origin, "main", "a.md", 1, 30)
            .await
            .unwrap_err();
        assert!(matches!(err, RemoteError::Refused(_)), "{err:?}");
    }

    #[tokio::test]
    async fn stack_verbs_default_to_stacks_unsupported() {
        // AlwaysOffline implements none of the four, so what runs here are the
        // trait's own default bodies.
        let provider = AlwaysOffline;
        let origin = sample_origin();
        assert!(matches!(
            provider.list_stacks(&origin, None).await,
            Err(RemoteError::StacksUnsupported)
        ));
        assert!(matches!(
            provider.create_stack(&origin, &[1, 2]).await,
            Err(RemoteError::StacksUnsupported)
        ));
        assert!(matches!(
            provider.extend_stack(&origin, 3, &[4]).await,
            Err(RemoteError::StacksUnsupported)
        ));
        assert!(matches!(
            provider.dissolve_stack(&origin, 3).await,
            Err(RemoteError::StacksUnsupported)
        ));
    }

    #[test]
    fn stack_info_carries_its_members_bottom_layer_first() {
        let stack = StackInfo {
            number: 9,
            open: true,
            members: vec![
                StackMember {
                    number: 4,
                    state: "open".to_string(),
                    head_sha: "aaa".to_string(),
                },
                StackMember {
                    number: 5,
                    state: "open".to_string(),
                    head_sha: "bbb".to_string(),
                },
            ],
        };
        assert!(stack.open);
        assert_eq!(stack.members[0].number, 4);
        assert_eq!(stack.members[1].head_sha, "bbb");
    }

    #[test]
    fn head_probe_changed_carries_head_and_optional_etag() {
        let probe = HeadProbe::Changed {
            head: "abc123".to_string(),
            etag: Some("W/\"abc\"".to_string()),
        };
        match probe {
            HeadProbe::Changed { head, etag } => {
                assert_eq!(head, "abc123");
                assert_eq!(etag.as_deref(), Some("W/\"abc\""));
            }
            HeadProbe::Unchanged => panic!("expected Changed"),
        }
        assert_eq!(HeadProbe::Unchanged, HeadProbe::Unchanged);
    }

    #[test]
    fn change_kind_renamed_carries_the_previous_path() {
        let change = UpstreamChange {
            path: "notes/new-name.md".to_string(),
            kind: ChangeKind::Renamed {
                previous: "notes/old-name.md".to_string(),
            },
            blob_sha: Some("deadbeef".to_string()),
        };
        match change.kind {
            ChangeKind::Renamed { previous } => assert_eq!(previous, "notes/old-name.md"),
            other => panic!("expected Renamed, got {other:?}"),
        }
    }

    #[test]
    fn tree_write_with_no_blob_sha_means_delete() {
        let delete = TreeWrite {
            path: "notes/retired.md".to_string(),
            write: TreeContent::Delete,
        };
        assert_eq!(delete.write.blob_sha(), None);
    }

    #[test]
    fn git_blob_sha_matches_git() {
        assert_eq!(
            git_blob_sha(b"hello\n"),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        // The empty blob every git repository knows.
        assert_eq!(
            git_blob_sha(b""),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
    }

    #[test]
    fn an_inline_text_names_the_sha_of_its_content() {
        let text = TreeContent::Text {
            content: "hello\n".to_string(),
            blob_sha: git_blob_sha(b"hello\n"),
        };
        assert_eq!(
            text.blob_sha(),
            Some("ce013625030ba8dba906f756967f9e9ca394464a")
        );
    }

    #[test]
    fn compare_result_reports_truncation_for_large_diffs() {
        let result = CompareResult {
            files: Vec::new(),
            truncated: true,
        };
        assert!(result.truncated);
        assert!(result.files.is_empty());
    }

    #[test]
    fn proposal_state_variants_are_distinct() {
        assert_ne!(ProposalState::Open, ProposalState::Merged);
        assert_ne!(ProposalState::Merged, ProposalState::Declined);
        assert_eq!(ProposalState::Open, ProposalState::Open);
    }

    #[test]
    fn proposal_handle_carries_number_and_url() {
        let handle = ProposalHandle {
            number: 42,
            url: "https://github.com/acme/brand-knowledge/pull/42".to_string(),
        };
        assert_eq!(handle.number, 42);
        assert!(handle.url.ends_with("/pull/42"));
    }
}

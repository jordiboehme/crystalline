//! Offline mock-server tests for `GitHubProvider`. Every test spins up a
//! throwaway axum server on an ephemeral localhost port and points the client
//! at it with `GitHubProvider::new(Some(base_url), token)`, so the suite never
//! touches the real network.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use crystalline_core::metrics;
use crystalline_remote::github::GitHubProvider;
use crystalline_remote::{
    ChangeKind, CommitIdentities, CommitIdentity, FileCommit, HeadProbe, OriginSpec,
    ProposalRequest, ProposalState, Provider, RemoteError, TreeContent, TreeWrite, git_blob_sha,
};
use tokio::net::TcpListener;

/// Starts `router` on an ephemeral localhost port and returns its base URL.
/// The server keeps serving for the rest of the test process; each test binds
/// its own port so tests never interfere with one another.
async fn spawn(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

fn origin() -> OriginSpec {
    OriginSpec {
        repo: "acme/brand-knowledge".to_string(),
        subpath: None,
        branch: "main".to_string(),
    }
}

// --- branch_head -------------------------------------------------------------

#[tokio::test]
async fn branch_head_reports_changed_then_unchanged_via_etag() {
    async fn ref_handler(headers: HeaderMap) -> Response {
        if headers.get("if-none-match").and_then(|v| v.to_str().ok()) == Some("\"abc123\"") {
            return StatusCode::NOT_MODIFIED.into_response();
        }
        (
            StatusCode::OK,
            [("ETag", "\"abc123\"")],
            axum::Json(serde_json::json!({"object": {"sha": "deadbeefcafe"}})),
        )
            .into_response()
    }

    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/ref/heads/main",
        get(ref_handler),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let probe = provider.branch_head(&origin(), None).await.unwrap();
    match probe {
        HeadProbe::Changed { head, etag } => {
            assert_eq!(head, "deadbeefcafe");
            assert_eq!(etag.as_deref(), Some("\"abc123\""));
        }
        HeadProbe::Unchanged => panic!("expected Changed on the first check"),
    }

    let probe = provider
        .branch_head(&origin(), Some("\"abc123\""))
        .await
        .unwrap();
    assert_eq!(
        probe,
        HeadProbe::Unchanged,
        "a matching If-None-Match answers 304"
    );
}

// --- compare -------------------------------------------------------------

fn added_file(name: &str, sha: &str) -> serde_json::Value {
    serde_json::json!({"filename": name, "status": "added", "sha": sha})
}

#[tokio::test]
async fn compare_stitches_pages_and_maps_every_status() {
    // A first, full page (100 entries: the per_page the client asks for),
    // so the client keeps paging; a second, partial page ends it.
    let mut page1_entries: Vec<serde_json::Value> = (0..99)
        .map(|i| added_file(&format!("file{i}.md"), &format!("sha{i}")))
        .collect();
    page1_entries.push(serde_json::json!({
        "filename": "new-name.md",
        "status": "renamed",
        "previous_filename": "old-name.md",
        "sha": "sha-renamed",
    }));
    assert_eq!(page1_entries.len(), 100, "a full page of 100");

    let page2_entries = vec![
        serde_json::json!({"filename": "modified.md", "status": "modified", "sha": "sha-mod"}),
        serde_json::json!({"filename": "changed.md", "status": "changed", "sha": "sha-changed"}),
        serde_json::json!({"filename": "removed.md", "status": "removed", "sha": "sha-removed"}),
    ];

    let page1 = serde_json::json!({"files": page1_entries});
    let page2 = serde_json::json!({"files": page2_entries});

    let app = Router::new().route(
        "/repos/acme/brand-knowledge/compare/basesha...headsha",
        get(move |Query(params): Query<HashMap<String, String>>| {
            let page1 = page1.clone();
            let page2 = page2.clone();
            async move {
                match params.get("page").map(String::as_str) {
                    Some("2") => Json(page2),
                    _ => Json(page1),
                }
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let result = provider
        .compare(&origin(), "basesha", "headsha")
        .await
        .unwrap();

    assert_eq!(result.files.len(), 103, "both pages stitched together");
    assert!(!result.truncated, "103 files is under the documented cap");

    let renamed = result
        .files
        .iter()
        .find(|f| f.path == "new-name.md")
        .expect("the renamed file is present");
    match &renamed.kind {
        ChangeKind::Renamed { previous } => assert_eq!(previous, "old-name.md"),
        other => panic!("expected Renamed, got {other:?}"),
    }
    assert_eq!(renamed.blob_sha.as_deref(), Some("sha-renamed"));

    let removed = result
        .files
        .iter()
        .find(|f| f.path == "removed.md")
        .expect("the removed file is present");
    assert!(matches!(removed.kind, ChangeKind::Removed));
    assert_eq!(removed.blob_sha, None, "a removal carries no blob sha");

    let modified = result
        .files
        .iter()
        .find(|f| f.path == "modified.md")
        .expect("the modified file is present");
    assert!(matches!(modified.kind, ChangeKind::Modified));

    let changed = result
        .files
        .iter()
        .find(|f| f.path == "changed.md")
        .expect("the 'changed' status file is present");
    assert!(
        matches!(changed.kind, ChangeKind::Modified),
        "'changed' maps the same as 'modified'"
    );
}

// --- blob -------------------------------------------------------------

#[tokio::test]
async fn blob_decodes_base64_with_embedded_newlines() {
    // GitHub wraps blob content base64 with embedded newlines; the encoded
    // form of b"hello world" split mid-string, as GitHub emits it.
    let encoded = BASE64.encode(b"hello world");
    let (head, tail) = encoded.split_at(encoded.len() / 2);
    let wrapped = format!("{head}\n{tail}\n");

    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/blobs/{sha}",
        get(move || {
            let wrapped = wrapped.clone();
            async move { Json(serde_json::json!({"content": wrapped, "encoding": "base64"})) }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let bytes = provider.blob(&origin(), "anysha").await.unwrap();
    assert_eq!(bytes, b"hello world");
}

// --- tarball -------------------------------------------------------------

/// Builds a tiny, deterministic tar.gz archive in memory: one file, one
/// entry, no filesystem access needed.
fn sample_tarball_bytes() -> Vec<u8> {
    let mut archive = Vec::new();
    {
        let encoder = flate2::write::GzEncoder::new(&mut archive, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let data: &[u8] = b"hello from the archive\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, "hello.txt", data).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
    }
    archive
}

#[tokio::test]
async fn tarball_round_trips_bytes_through_a_redirect() {
    let bytes = sample_tarball_bytes();
    let bytes_for_route = bytes.clone();

    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/tarball/{commit}",
            get(|| async { axum::response::Redirect::to("/actual-tarball") }),
        )
        .route(
            "/actual-tarball",
            get(move || {
                let bytes = bytes_for_route.clone();
                async move {
                    (
                        StatusCode::OK,
                        [("Content-Type", "application/gzip")],
                        bytes,
                    )
                }
            }),
        );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let downloaded = provider.tarball(&origin(), "deadbeef").await.unwrap();
    assert_eq!(
        downloaded, bytes,
        "the redirect is followed and bytes match exactly"
    );
}

// --- create_blob / create_tree / create_commit / create_branch ----------

#[derive(Default)]
struct Captured {
    blob_body: Mutex<Option<serde_json::Value>>,
    tree_body: Mutex<Option<serde_json::Value>>,
    commit_body: Mutex<Option<serde_json::Value>>,
    branch_body: Mutex<Option<serde_json::Value>>,
}

#[tokio::test]
async fn create_blob_tree_commit_and_branch_send_the_documented_bodies() {
    let state = Arc::new(Captured::default());

    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/git/blobs",
            post(
                |State(state): State<Arc<Captured>>, Json(body): Json<serde_json::Value>| async move {
                    *state.blob_body.lock().unwrap() = Some(body);
                    Json(serde_json::json!({"sha": "blobsha1"}))
                },
            ),
        )
        .route(
            "/repos/acme/brand-knowledge/git/commits/parentsha1",
            get(|| async { Json(serde_json::json!({"tree": {"sha": "basetree1"}})) }),
        )
        .route(
            "/repos/acme/brand-knowledge/git/trees",
            post(
                |State(state): State<Arc<Captured>>, Json(body): Json<serde_json::Value>| async move {
                    *state.tree_body.lock().unwrap() = Some(body);
                    Json(serde_json::json!({"sha": "treesha1"}))
                },
            ),
        )
        .route(
            "/repos/acme/brand-knowledge/git/commits",
            post(
                |State(state): State<Arc<Captured>>, Json(body): Json<serde_json::Value>| async move {
                    *state.commit_body.lock().unwrap() = Some(body);
                    Json(serde_json::json!({"sha": "commitsha1"}))
                },
            ),
        )
        .route(
            "/repos/acme/brand-knowledge/git/refs",
            post(
                |State(state): State<Arc<Captured>>, Json(body): Json<serde_json::Value>| async move {
                    *state.branch_body.lock().unwrap() = Some(body);
                    (
                        StatusCode::CREATED,
                        Json(serde_json::json!({"ref": "refs/heads/feature-x"})),
                    )
                },
            ),
        )
        .with_state(state.clone());

    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let content = b"new content";
    let blob_sha = provider.create_blob(&origin(), content).await.unwrap();
    assert_eq!(blob_sha, "blobsha1");

    let tree_sha = provider
        .create_tree(
            &origin(),
            "parentsha1",
            &[
                TreeWrite {
                    path: "a.md".to_string(),
                    write: TreeContent::Blob {
                        blob_sha: blob_sha.clone(),
                    },
                },
                TreeWrite {
                    path: "b.md".to_string(),
                    write: TreeContent::Delete,
                },
                TreeWrite {
                    path: "c.md".to_string(),
                    write: TreeContent::Text {
                        content: "inline\n".to_string(),
                        blob_sha: git_blob_sha(b"inline\n"),
                    },
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(tree_sha, "treesha1");

    let commit_sha = provider
        .create_commit(
            &origin(),
            "message here",
            &tree_sha,
            &["parentsha1".to_string()],
        )
        .await
        .unwrap();
    assert_eq!(commit_sha, "commitsha1");

    provider
        .create_branch(&origin(), "feature-x", &commit_sha)
        .await
        .unwrap();

    let blob_body = state.blob_body.lock().unwrap().clone().unwrap();
    assert_eq!(blob_body["encoding"], "base64");
    assert_eq!(blob_body["content"], BASE64.encode(content));

    let tree_body = state.tree_body.lock().unwrap().clone().unwrap();
    assert_eq!(tree_body["base_tree"], "basetree1");
    assert_eq!(tree_body["tree"][0]["path"], "a.md");
    assert_eq!(tree_body["tree"][0]["mode"], "100644");
    assert_eq!(tree_body["tree"][0]["type"], "blob");
    assert_eq!(tree_body["tree"][0]["sha"], "blobsha1");
    assert_eq!(tree_body["tree"][1]["path"], "b.md");
    assert!(
        tree_body["tree"][1]["sha"].is_null(),
        "deleting a path serializes sha: null rather than omitting it"
    );
    assert_eq!(tree_body["tree"][2]["path"], "c.md");
    assert_eq!(tree_body["tree"][2]["content"], "inline\n");
    assert!(
        tree_body["tree"][2].get("sha").is_none(),
        "inline text names no sha, a null one would delete the path"
    );

    let commit_body = state.commit_body.lock().unwrap().clone().unwrap();
    assert_eq!(commit_body["message"], "message here");
    assert_eq!(commit_body["tree"], "treesha1");
    assert_eq!(commit_body["parents"], serde_json::json!(["parentsha1"]));

    let branch_body = state.branch_body.lock().unwrap().clone().unwrap();
    assert_eq!(branch_body["ref"], "refs/heads/feature-x");
    assert_eq!(branch_body["sha"], "commitsha1");
}

/// A forge that answers only `POST .../git/commits` and keeps its body.
async fn commit_capture() -> (Arc<Captured>, String) {
    let state = Arc::new(Captured::default());
    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/git/commits",
            post(
                |State(state): State<Arc<Captured>>, Json(body): Json<serde_json::Value>| async move {
                    *state.commit_body.lock().unwrap() = Some(body);
                    Json(serde_json::json!({"sha": "commitsha1"}))
                },
            ),
        )
        .with_state(state.clone());
    let base = spawn(app).await;
    (state, base)
}

#[tokio::test]
async fn create_commit_sends_author_and_committer_when_set() {
    let (state, base) = commit_capture().await;
    let provider = GitHubProvider::new(Some(base), None).with_commit_identities(CommitIdentities {
        author: CommitIdentity {
            name: "Ada Lovelace".to_string(),
            email: "ada@example.com".to_string(),
        },
        committer: CommitIdentity {
            name: "crystalline-acme[bot]".to_string(),
            email: "41898282+crystalline-acme[bot]@users.noreply.github.com".to_string(),
        },
    });
    provider
        .create_commit(&origin(), "message", "treesha1", &["p1".to_string()])
        .await
        .unwrap();

    let body = state.commit_body.lock().unwrap().clone().unwrap();
    assert_eq!(body["author"]["name"], "Ada Lovelace");
    assert_eq!(body["author"]["email"], "ada@example.com");
    assert_eq!(body["committer"]["name"], "crystalline-acme[bot]");
    assert_eq!(
        body["committer"]["email"],
        "41898282+crystalline-acme[bot]@users.noreply.github.com"
    );
    assert_eq!(body["message"], "message");
}

#[tokio::test]
async fn create_commit_omits_both_by_default() {
    let (state, base) = commit_capture().await;
    let provider = GitHubProvider::new(Some(base), None);
    provider
        .create_commit(&origin(), "message", "treesha1", &["p1".to_string()])
        .await
        .unwrap();

    let body = state.commit_body.lock().unwrap().clone().unwrap();
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert!(
        !keys.iter().any(|k| *k == "author" || *k == "committer"),
        "no identity keys without identities: {keys:?}"
    );
}

#[tokio::test]
async fn a_root_tree_is_posted_without_a_base_tree() {
    let state = Arc::new(Captured::default());
    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/git/trees",
            post(
                |State(state): State<Arc<Captured>>, Json(body): Json<serde_json::Value>| async move {
                    *state.tree_body.lock().unwrap() = Some(body);
                    Json(serde_json::json!({"sha": "roottree1"}))
                },
            ),
        )
        .with_state(state.clone());
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let tree_sha = provider
        .create_root_tree(
            &origin(),
            &[TreeWrite {
                path: "reflections/a.md".to_string(),
                write: TreeContent::Blob {
                    blob_sha: "blobsha1".to_string(),
                },
            }],
        )
        .await
        .unwrap();
    assert_eq!(tree_sha, "roottree1");

    let tree_body = state.tree_body.lock().unwrap().clone().unwrap();
    assert!(
        tree_body.get("base_tree").is_none(),
        "a root tree names no base: {tree_body}"
    );
    assert_eq!(tree_body["tree"][0]["path"], "reflections/a.md");
    assert_eq!(tree_body["tree"][0]["sha"], "blobsha1");
}

#[tokio::test]
async fn delete_branch_sends_delete_to_the_ref_path() {
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/refs/heads/crystalline-share-1",
        delete(|| async { StatusCode::NO_CONTENT }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    provider
        .delete_branch(&origin(), "crystalline-share-1")
        .await
        .unwrap();
}

// --- create_proposal / proposal_state -------------------------------------

#[tokio::test]
async fn create_proposal_posts_the_documented_body() {
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls",
        post(|Json(body): Json<serde_json::Value>| async move {
            assert_eq!(body["title"], "Share updates");
            assert_eq!(body["body"], "See what changed.");
            assert_eq!(body["head"], "crystalline/share-1");
            assert_eq!(body["base"], "main");
            Json(serde_json::json!({
                "number": 42,
                "html_url": "https://github.com/acme/brand-knowledge/pull/42",
            }))
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let handle = provider
        .create_proposal(
            &origin(),
            &ProposalRequest {
                title: "Share updates".to_string(),
                body: "See what changed.".to_string(),
                branch: "crystalline/share-1".to_string(),
                base_branch: "main".to_string(),
            },
        )
        .await
        .unwrap();

    assert_eq!(handle.number, 42);
    assert_eq!(
        handle.url,
        "https://github.com/acme/brand-knowledge/pull/42"
    );
}

#[tokio::test]
async fn proposal_state_maps_open_merged_and_declined() {
    async fn handler(Path(number): Path<u64>) -> Json<serde_json::Value> {
        let body = match number {
            1 => serde_json::json!({"state": "open", "merged": false}),
            2 => serde_json::json!({
                "state": "closed",
                "merged": true,
                "merged_at": "2026-01-01T00:00:00Z",
            }),
            3 => serde_json::json!({"state": "closed", "merged": false}),
            other => panic!("unexpected pull number {other}"),
        };
        Json(body)
    }
    let app = Router::new().route("/repos/acme/brand-knowledge/pulls/{number}", get(handler));
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    assert_eq!(
        provider.proposal_state(&origin(), 1).await.unwrap(),
        ProposalState::Open
    );
    assert_eq!(
        provider.proposal_state(&origin(), 2).await.unwrap(),
        ProposalState::Merged
    );
    assert_eq!(
        provider.proposal_state(&origin(), 3).await.unwrap(),
        ProposalState::Declined
    );
}

// --- error mapping -------------------------------------------------------

#[tokio::test]
async fn unauthorized_maps_to_auth_expired_with_a_token_and_not_connected_without() {
    async fn handler() -> (StatusCode, Json<serde_json::Value>) {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"message": "Bad credentials"})),
        )
    }
    let app = Router::new().route("/user", get(handler));
    let base = spawn(app).await;

    let with_token = GitHubProvider::new(Some(base.clone()), Some("tok".to_string()));
    let err = with_token.current_user().await.unwrap_err();
    assert!(matches!(err, RemoteError::AuthExpired { .. }), "{err:?}");

    let without_token = GitHubProvider::new(Some(base), None);
    let err = without_token.current_user().await.unwrap_err();
    assert!(matches!(err, RemoteError::NotConnected), "{err:?}");
}

#[tokio::test]
async fn rate_limit_headers_map_to_rate_limited_with_a_parsed_reset() {
    async fn handler() -> Response {
        (
            StatusCode::FORBIDDEN,
            [
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", "4102444800"),
            ],
            Json(serde_json::json!({"message": "rate limit exceeded"})),
        )
            .into_response()
    }
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/ref/heads/main",
        get(handler),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::RateLimited { reset, .. } => {
            assert_eq!(
                reset,
                crystalline_core::time::Stamp::from_unix(4_102_444_800, 0)
            );
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

#[tokio::test]
async fn retry_after_alone_still_maps_to_rate_limited() {
    async fn handler() -> Response {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "300")],
            Json(serde_json::json!({"message": "slow down"})),
        )
            .into_response()
    }
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/ref/heads/main",
        get(handler),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let before = crystalline_core::time::now();
    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::RateLimited {
            reset: Some(reset),
            answer: Some(_),
        } => {
            assert!(
                reset >= before,
                "the reset is computed from now + retry-after"
            );
        }
        other => panic!("expected a RateLimited with a reset, got {other:?}"),
    }
}

#[tokio::test]
async fn not_found_on_a_repo_scoped_endpoint_maps_to_repo_not_found() {
    async fn handler() -> (StatusCode, Json<serde_json::Value>) {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"message": "Not Found"})),
        )
    }
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/ref/heads/main",
        get(handler),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::RepoNotFound { repo, .. } => assert_eq!(repo, "acme/brand-knowledge"),
        other => panic!("expected RepoNotFound, got {other:?}"),
    }
}

// --- default_branch ------------------------------------------------------------

#[tokio::test]
async fn default_branch_reads_the_repository_default() {
    async fn handler() -> Json<serde_json::Value> {
        Json(serde_json::json!({"name": "brand-knowledge", "default_branch": "trunk"}))
    }
    let app = Router::new().route("/repos/acme/brand-knowledge", get(handler));
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    assert_eq!(
        provider
            .default_branch("acme/brand-knowledge")
            .await
            .unwrap(),
        "trunk"
    );
}

#[tokio::test]
async fn default_branch_of_a_missing_repository_is_repo_not_found() {
    async fn handler() -> (StatusCode, Json<serde_json::Value>) {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"message": "Not Found"})),
        )
    }
    let app = Router::new().route("/repos/acme/brand-knowledge", get(handler));
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    match provider.default_branch("acme/brand-knowledge").await {
        Err(RemoteError::RepoNotFound { repo, .. }) => assert_eq!(repo, "acme/brand-knowledge"),
        other => panic!("expected RepoNotFound, got {other:?}"),
    }
}

/// The body GitHub sends when a SAML-enforced organization refuses a token
/// that is not authorized for it, verbatim.
const SAML_BODY: &str = "Resource protected by organization SAML enforcement. \
     You must grant your OAuth token access to this organization.";

/// The body GitHub sends when an organization with OAuth App access
/// restrictions has not approved the app, verbatim apart from the org name.
const OAUTH_RESTRICTION_BODY: &str = "Although you appear to have the correct authorization credentials, the `acme` \
     organization has enabled OAuth App access restrictions, meaning that data access \
     to third-parties is limited.";

/// The head endpoint every error-mapping test below points at, so each one
/// only has to supply its handler.
fn ref_route(handler: axum::routing::MethodRouter) -> Router {
    Router::new().route("/repos/acme/brand-knowledge/git/ref/heads/main", handler)
}

#[tokio::test]
async fn saml_403_with_the_sso_header_maps_to_sso_authorization_required() {
    async fn handler() -> Response {
        (
            StatusCode::FORBIDDEN,
            [(
                "x-github-sso",
                "required; url=https://github.com/orgs/acme/sso?authorization_request=abc",
            )],
            Json(serde_json::json!({"message": SAML_BODY})),
        )
            .into_response()
    }
    let base = spawn(ref_route(get(handler))).await;
    let provider = GitHubProvider::new(Some(base), Some("tok".to_string()));

    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::SsoAuthorizationRequired { org, url } => {
            assert_eq!(org, "acme");
            assert_eq!(
                url,
                "https://github.com/orgs/acme/sso?authorization_request=abc"
            );
        }
        other => panic!("expected SsoAuthorizationRequired, got {other:?}"),
    }
}

/// The organization GitHub names in the SSO url is the authoritative one:
/// an enterprise routinely enforces single sign-on under an org that is not
/// the repository's owner, and sending the person to the wrong org's page
/// would be the same class of wrong answer as the collaborator advice.
#[tokio::test]
async fn the_sso_header_org_wins_over_the_repository_owner() {
    async fn handler() -> Response {
        (
            StatusCode::FORBIDDEN,
            [(
                "x-github-sso",
                "required; url=https://github.com/orgs/acme-enterprise/sso?authorization_request=xyz",
            )],
            Json(serde_json::json!({"message": SAML_BODY})),
        )
            .into_response()
    }
    let base = spawn(ref_route(get(handler))).await;
    let provider = GitHubProvider::new(Some(base), Some("tok".to_string()));

    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::SsoAuthorizationRequired { org, .. } => assert_eq!(org, "acme-enterprise"),
        other => panic!("expected SsoAuthorizationRequired, got {other:?}"),
    }
}

/// GitHub does not always send the header. The message still has to name an
/// organization and a page, so both fall back: the repository owner, and the
/// authorized-apps page derived from this instance's host.
#[tokio::test]
async fn saml_403_without_the_header_falls_back_to_the_owner_and_the_apps_page() {
    async fn handler() -> Response {
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"message": SAML_BODY})),
        )
            .into_response()
    }
    let base = spawn(ref_route(get(handler))).await;
    let provider = GitHubProvider::new(Some(base.clone()), Some("tok".to_string()));

    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::SsoAuthorizationRequired { org, url } => {
            assert_eq!(org, "acme");
            assert_eq!(url, format!("{base}/settings/connections/applications"));
        }
        other => panic!("expected SsoAuthorizationRequired, got {other:?}"),
    }
}

#[tokio::test]
async fn oauth_app_restriction_403_maps_to_oauth_app_restricted() {
    async fn handler() -> Response {
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"message": OAUTH_RESTRICTION_BODY})),
        )
            .into_response()
    }
    let base = spawn(ref_route(get(handler))).await;
    let provider = GitHubProvider::new(Some(base), Some("tok".to_string()));

    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::OauthAppRestricted { org } => assert_eq!(org, "acme"),
        other => panic!("expected OauthAppRestricted, got {other:?}"),
    }
}

/// Only the two documented policy refusals are reworded. Every other 403 -
/// a token that genuinely cannot write the repository, most of all - keeps
/// GitHub's own message so the personal-mode teaching still fires.
#[tokio::test]
async fn an_unrelated_403_stays_a_plain_api_error() {
    async fn handler() -> Response {
        (
            StatusCode::FORBIDDEN,
            Json(
                serde_json::json!({"message": "Resource not accessible by personal access token"}),
            ),
        )
            .into_response()
    }
    let base = spawn(ref_route(get(handler))).await;
    let provider = GitHubProvider::new(Some(base), Some("tok".to_string()));

    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::Api {
            status, message, ..
        } => {
            assert_eq!(status, 403);
            assert_eq!(message, "Resource not accessible by personal access token");
        }
        other => panic!("expected a plain Api error, got {other:?}"),
    }
}

/// A rate limit is still a rate limit even when the body mentions SAML: the
/// exhausted-quota check runs first and keeps its own answer.
#[tokio::test]
async fn a_rate_limited_403_stays_rate_limited_whatever_the_body_says() {
    async fn handler() -> Response {
        (
            StatusCode::FORBIDDEN,
            [
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", "4102444800"),
            ],
            Json(serde_json::json!({"message": SAML_BODY})),
        )
            .into_response()
    }
    let base = spawn(ref_route(get(handler))).await;
    let provider = GitHubProvider::new(Some(base), Some("tok".to_string()));

    let err = provider.branch_head(&origin(), None).await.unwrap_err();
    match err {
        RemoteError::RateLimited { reset, .. } => {
            assert_eq!(
                reset,
                crystalline_core::time::Stamp::from_unix(4_102_444_800, 0)
            );
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

#[tokio::test]
async fn connection_refused_maps_to_offline() {
    // Bind to grab a free port, then drop the listener: nothing answers
    // there, so a connection attempt is refused immediately.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let provider = GitHubProvider::new(Some(format!("http://{addr}")), None);
    let err = provider.current_user().await.unwrap_err();
    assert!(matches!(err, RemoteError::Offline { .. }), "{err:?}");
}

// --- auth header presence -------------------------------------------------

#[tokio::test]
async fn authorization_header_is_sent_only_when_a_token_is_configured() {
    async fn handler(headers: HeaderMap) -> Json<serde_json::Value> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        Json(serde_json::json!({"login": auth}))
    }
    let app = Router::new().route("/user", get(handler));
    let base = spawn(app).await;

    let with_token = GitHubProvider::new(Some(base.clone()), Some("secret-token".to_string()));
    let login = with_token.current_user().await.unwrap();
    assert_eq!(login, "Bearer secret-token");

    let without_token = GitHubProvider::new(Some(base), None);
    let login = without_token.current_user().await.unwrap();
    assert_eq!(
        login, "",
        "no Authorization header reaches the server at all"
    );
}

// --- branch_ref --------------------------------------------------------------

#[tokio::test]
async fn branch_ref_reports_the_sha_and_none_on_404() {
    // A wildcard, not `{name}`: a share branch is `crystalline/share-<domain>`
    // and spans two path segments, exactly as it does against GitHub.
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/ref/heads/{*name}",
        get(|Path(name): Path<String>| async move {
            if name == "crystalline/share-eng-1" {
                Json(serde_json::json!({"object": {"sha": "feedbead"}})).into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    assert_eq!(
        provider
            .branch_ref(&origin(), "crystalline/share-eng-1")
            .await
            .unwrap(),
        Some("feedbead".to_string())
    );
    assert_eq!(provider.branch_ref(&origin(), "gone").await.unwrap(), None);
}

// --- read_file ---------------------------------------------------------------

/// What the contents fake saw on its one route: the file path, the decoded
/// `ref` query and every `Accept` value the request carried.
#[derive(Default, Clone)]
struct ContentsSeen {
    path: Option<String>,
    reference: Option<String>,
    accept: Vec<String>,
}

/// A contents endpoint that answers `body` for `team/eng/MANIFEST.md` and 404
/// for anything else, recording what each request carried.
async fn contents_fake(body: &'static [u8]) -> (String, Arc<Mutex<ContentsSeen>>) {
    let seen: Arc<Mutex<ContentsSeen>> = Arc::default();
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/contents/{*path}",
        get(
            move |Path(path): Path<String>,
                  Query(params): Query<HashMap<String, String>>,
                  headers: HeaderMap| {
                let state = state.clone();
                async move {
                    *state.lock().unwrap() = ContentsSeen {
                        path: Some(path.clone()),
                        reference: params.get("ref").cloned(),
                        accept: headers
                            .get_all("accept")
                            .iter()
                            .map(|v| v.to_str().unwrap().to_string())
                            .collect(),
                    };
                    if path == "team/eng/MANIFEST.md" {
                        (StatusCode::OK, body).into_response()
                    } else {
                        (
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({"message": "Not Found"})),
                        )
                            .into_response()
                    }
                }
            },
        ),
    );
    (spawn(app).await, seen)
}

#[tokio::test]
async fn read_file_returns_the_raw_body_and_sends_the_ref() {
    let (base, seen) = contents_fake(b"---\ndomain_name: eng\n---\n").await;
    let provider = GitHubProvider::new(Some(base), None);

    // A branch name carrying a slash, a space and an ampersand: the ref must
    // arrive whole, not split into a second query parameter.
    let bytes = provider
        .read_file(&origin(), "release/2026 q3&x", "team/eng/MANIFEST.md")
        .await
        .unwrap();
    assert_eq!(
        bytes.as_deref(),
        Some(b"---\ndomain_name: eng\n---\n".as_slice())
    );

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.path.as_deref(), Some("team/eng/MANIFEST.md"));
    assert_eq!(seen.reference.as_deref(), Some("release/2026 q3&x"));
    assert_eq!(
        seen.accept,
        vec!["application/vnd.github.raw+json".to_string()],
        "exactly one Accept, the raw media type"
    );
}

#[tokio::test]
async fn read_file_answers_none_on_404() {
    let (base, seen) = contents_fake(b"unused").await;
    let provider = GitHubProvider::new(Some(base), None);

    let bytes = provider
        .read_file(&origin(), "main", "MANIFEST.md")
        .await
        .unwrap();
    assert_eq!(bytes, None, "no such file is an answer, not a failure");
    assert_eq!(seen.lock().unwrap().reference.as_deref(), Some("main"));
}

// --- update_branch -----------------------------------------------------------

#[tokio::test]
async fn update_branch_patches_the_ref_without_force() {
    let seen: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/refs/heads/{*name}",
        axum::routing::patch(move |body: Json<serde_json::Value>| {
            let state = state.clone();
            async move {
                *state.lock().unwrap() = Some(body.0);
                Json(serde_json::json!({"object": {"sha": "cafe"}}))
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    provider
        .update_branch(&origin(), "crystalline/share-eng-1", "cafe", false)
        .await
        .unwrap();
    let body = seen.lock().unwrap().clone().unwrap();
    assert_eq!(body["sha"], "cafe");
    assert_eq!(body["force"], false);
}

#[tokio::test]
async fn update_branch_with_force_sends_force_true() {
    // A layer branch is rewritten in place when the layers below it move, so
    // its new commit is not a descendant of the old one. That is the one
    // branch move that must carry `force: true`.
    let seen: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/refs/heads/{*name}",
        axum::routing::patch(move |body: Json<serde_json::Value>| {
            let state = state.clone();
            async move {
                *state.lock().unwrap() = Some(body.0);
                Json(serde_json::json!({"object": {"sha": "beef"}}))
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    provider
        .update_branch(&origin(), "crystalline/share-eng-1", "beef", true)
        .await
        .unwrap();
    let body = seen.lock().unwrap().clone().unwrap();
    assert_eq!(body["sha"], "beef");
    assert_eq!(body["force"], true);
}

// --- update_proposal / close_proposal ---------------------------------------

#[tokio::test]
async fn update_proposal_patches_body_and_only_a_supplied_title() {
    let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls/{number}",
        axum::routing::patch(move |body: Json<serde_json::Value>| {
            let state = state.clone();
            async move {
                state.lock().unwrap().push(body.0);
                Json(serde_json::json!({"number": 4}))
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    provider
        .update_proposal(&origin(), 4, None, Some("fresh body"), None)
        .await
        .unwrap();
    provider
        .update_proposal(&origin(), 4, Some("New title"), Some("fresh body"), None)
        .await
        .unwrap();
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(bodies[0]["body"], "fresh body");
    assert!(bodies[0].get("title").is_none(), "{:?}", bodies[0]);
    assert_eq!(bodies[1]["title"], "New title");
}

#[tokio::test]
async fn update_proposal_can_retarget_the_base_without_touching_the_body() {
    // Restacking a layer retargets its proposal at the layer below it. That
    // PATCH must carry the base and nothing else: a body key would overwrite
    // whatever a reviewer or a later share left there.
    let seen: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls/{number}",
        axum::routing::patch(move |body: Json<serde_json::Value>| {
            let state = state.clone();
            async move {
                *state.lock().unwrap() = Some(body.0);
                Json(serde_json::json!({"number": 7}))
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    provider
        .update_proposal(&origin(), 7, None, None, Some("layer-a"))
        .await
        .unwrap();
    let body = seen.lock().unwrap().clone().unwrap();
    assert_eq!(body, serde_json::json!({"base": "layer-a"}), "{body:?}");
}

#[tokio::test]
async fn close_proposal_patches_state_closed() {
    let seen: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls/{number}",
        axum::routing::patch(move |body: Json<serde_json::Value>| {
            let state = state.clone();
            async move {
                *state.lock().unwrap() = Some(body.0);
                Json(serde_json::json!({"number": 4}))
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    provider.close_proposal(&origin(), 4).await.unwrap();
    assert_eq!(seen.lock().unwrap().clone().unwrap()["state"], "closed");
}

// --- proposal_feedback -------------------------------------------------------

#[tokio::test]
async fn proposal_feedback_maps_the_three_channels_and_the_review_state_table() {
    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/pulls/4/reviews",
            get(|| async {
                Json(serde_json::json!([
                    {"user": {"login": "ana"}, "state": "APPROVED", "body": "", "submitted_at": "2026-08-20T09:00:00Z"},
                    {"user": {"login": "bob"}, "state": "CHANGES_REQUESTED", "body": "needs sources", "submitted_at": "2026-08-20T10:00:00Z"},
                    {"user": {"login": "bob"}, "state": "COMMENTED", "body": "", "submitted_at": "2026-08-20T11:00:00Z"}
                ]))
            }),
        )
        .route(
            "/repos/acme/brand-knowledge/pulls/4/comments",
            get(|| async {
                Json(serde_json::json!([
                    {"user": {"login": "bob"}, "body": "cite the incident", "path": "notes/a.md", "line": 12, "created_at": "2026-08-20T10:01:00Z"}
                ]))
            }),
        )
        .route(
            "/repos/acme/brand-knowledge/issues/4/comments",
            get(|| async {
                Json(serde_json::json!([
                    {"user": {"login": "ana"}, "body": "thanks!", "created_at": "2026-08-20T12:00:00Z"}
                ]))
            }),
        );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    let fb = provider.proposal_feedback(&origin(), 4).await.unwrap();
    // bob's latest non-empty state is CHANGES_REQUESTED (the later bare
    // COMMENTED with an empty body does not displace it), and any reviewer at
    // changes_requested wins over ana's approval.
    assert_eq!(fb.review_state.as_deref(), Some("changes_requested"));
    // One review item (only non-empty review bodies become items), one review
    // comment with path and line, one issue comment; nobody is filtered out.
    let kinds: Vec<_> = fb.items.iter().map(|i| i.kind).collect();
    assert_eq!(
        kinds,
        vec![
            crystalline_remote::state::FeedbackKind::Review,
            crystalline_remote::state::FeedbackKind::ReviewComment,
            crystalline_remote::state::FeedbackKind::Comment,
        ]
    );
    let inline = &fb.items[1];
    assert_eq!(inline.path.as_deref(), Some("notes/a.md"));
    assert_eq!(inline.line, Some(12));
    assert_eq!(inline.author, "bob");
}

#[tokio::test]
async fn proposal_feedback_pages_every_channel_until_a_short_page() {
    // GitHub returns each of the three channels oldest first, so a client that
    // read only the first page would drop exactly the newest feedback. Every
    // channel here is one full page plus a short one; all three tails must
    // survive into the result.
    fn page_of(q: &HashMap<String, String>, tail: serde_json::Value) -> serde_json::Value {
        assert_eq!(q.get("per_page").map(String::as_str), Some("100"));
        let page: usize = q.get("page").unwrap().parse().unwrap();
        if page == 1 {
            let rows: Vec<serde_json::Value> = (0..100).map(|_| tail.clone()).collect();
            serde_json::Value::Array(rows)
        } else {
            serde_json::Value::Array(vec![tail])
        }
    }

    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/pulls/4/reviews",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                Json(page_of(
                    &q,
                    serde_json::json!({"user": {"login": "ana"}, "state": "COMMENTED", "body": "a review body", "submitted_at": "2026-08-20T09:00:00Z"}),
                ))
            }),
        )
        .route(
            "/repos/acme/brand-knowledge/pulls/4/comments",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                Json(page_of(
                    &q,
                    serde_json::json!({"user": {"login": "bob"}, "body": "inline", "path": "notes/a.md", "line": 3, "created_at": "2026-08-20T10:00:00Z"}),
                ))
            }),
        )
        .route(
            "/repos/acme/brand-knowledge/issues/4/comments",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                Json(page_of(
                    &q,
                    serde_json::json!({"user": {"login": "ana"}, "body": "chat", "created_at": "2026-08-20T11:00:00Z"}),
                ))
            }),
        );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    let fb = provider.proposal_feedback(&origin(), 4).await.unwrap();

    let count = |kind: crystalline_remote::state::FeedbackKind| {
        fb.items.iter().filter(|i| i.kind == kind).count()
    };
    assert_eq!(count(crystalline_remote::state::FeedbackKind::Review), 101);
    assert_eq!(
        count(crystalline_remote::state::FeedbackKind::ReviewComment),
        101
    );
    assert_eq!(count(crystalline_remote::state::FeedbackKind::Comment), 101);
    assert_eq!(fb.review_state.as_deref(), Some("commented"));
}

// --- list_open_proposals -----------------------------------------------------

#[tokio::test]
async fn list_open_proposals_pages_until_a_short_page() {
    // Page 1 full (100 entries), page 2 short (1 entry): the client follows
    // `page` exactly like compare does.
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls",
        get(|Query(q): Query<HashMap<String, String>>| async move {
            assert_eq!(q.get("state").map(String::as_str), Some("open"));
            assert_eq!(q.get("per_page").map(String::as_str), Some("100"));
            let page: usize = q.get("page").unwrap().parse().unwrap();
            let rows: Vec<serde_json::Value> = if page == 1 {
                (1..=100)
                    .map(|n| serde_json::json!({"number": n, "html_url": format!("https://github.com/acme/brand-knowledge/pull/{n}"), "head": {"ref": format!("b{n}"), "sha": format!("s{n}")}, "base": {"ref": "main"}}))
                    .collect()
            } else {
                vec![serde_json::json!({"number": 101, "html_url": "https://github.com/acme/brand-knowledge/pull/101", "head": {"ref": "b101", "sha": "s101"}, "base": {"ref": "main"}})]
            };
            Json(serde_json::Value::Array(rows))
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    let open = provider.list_open_proposals(&origin()).await.unwrap();
    assert_eq!(open.len(), 101);
    assert_eq!(open[0].number, 1);
    assert_eq!(
        open[0].url,
        "https://github.com/acme/brand-knowledge/pull/1"
    );
    assert_eq!(open[0].branch, "b1");
    assert_eq!(open[0].head_sha, "s1");
    assert_eq!(open[0].base, "main");
    assert_eq!(open[100].number, 101);
}

#[tokio::test]
async fn an_open_pull_request_without_a_base_is_not_listed_as_based_nowhere() {
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls",
        get(|| async {
            Json(serde_json::json!([{"number": 1, "html_url": "https://github.com/acme/brand-knowledge/pull/1", "head": {"ref": "b1", "sha": "s1"}}]))
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    assert!(
        provider.list_open_proposals(&origin()).await.is_err(),
        "a row with no base must fail the listing, never default to an empty base"
    );
}

#[tokio::test]
async fn list_open_proposals_reads_the_head_repository_when_there_is_one() {
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls",
        get(|| async {
            Json(serde_json::json!([
                {"number": 1, "html_url": "https://github.com/acme/brand-knowledge/pull/1", "head": {"ref": "b1", "sha": "s1", "repo": {"full_name": "acme/brand-knowledge"}}, "base": {"ref": "main"}},
                {"number": 2, "html_url": "https://github.com/acme/brand-knowledge/pull/2", "head": {"ref": "b2", "sha": "s2", "repo": null}, "base": {"ref": "main"}},
                {"number": 3, "html_url": "https://github.com/acme/brand-knowledge/pull/3", "head": {"ref": "b3", "sha": "s3"}, "base": {"ref": "main"}},
            ]))
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);
    let open = provider.list_open_proposals(&origin()).await.unwrap();
    assert_eq!(open[0].head_repo.as_deref(), Some("acme/brand-knowledge"));
    assert_eq!(open[1].head_repo, None, "a deleted fork");
    assert_eq!(open[2].head_repo, None, "no repo key at all");
}

// --- stacks ------------------------------------------------------------------

/// One stack as GitHub's stack endpoints report it, with two members.
fn stack_json() -> serde_json::Value {
    serde_json::json!({
        "number": 42,
        "open": true,
        "pull_requests": [
            {"number": 6, "state": "open", "head": {"ref": "layer-a", "sha": "aaa111"}},
            {"number": 8, "state": "closed", "head": {"ref": "layer-b", "sha": "bbb222"}},
        ],
    })
}

#[tokio::test]
async fn list_stacks_maps_members_and_filters_by_pull_request() {
    // The query is captured rather than asserted inside the handler: an
    // assert that fires in there unwinds the connection, and the client
    // reads a dropped socket instead of the message that says what broke.
    let seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/stacks",
        get(move |Query(q): Query<HashMap<String, String>>| {
            let state = state.clone();
            async move {
                *state.lock().unwrap() = q.get("pull_request").cloned();
                Json(serde_json::json!([stack_json()]))
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let stacks = provider.list_stacks(&origin(), Some(6)).await.unwrap();
    assert_eq!(
        seen.lock().unwrap().as_deref(),
        Some("6"),
        "a proposal number narrows the listing to that proposal's stack"
    );
    assert_eq!(stacks.len(), 1);
    assert_eq!(stacks[0].number, 42);
    assert!(stacks[0].open);
    assert_eq!(stacks[0].members.len(), 2);
    assert_eq!(stacks[0].members[0].number, 6);
    assert_eq!(stacks[0].members[0].state, "open");
    assert_eq!(stacks[0].members[0].head_sha, "aaa111");
    assert_eq!(stacks[0].members[1].number, 8);
    assert_eq!(stacks[0].members[1].state, "closed");
    assert_eq!(stacks[0].members[1].head_sha, "bbb222");
}

#[tokio::test]
async fn list_stacks_404_reads_as_stacks_unsupported() {
    // A forge with no stack endpoints answers 404 here. That is an answer
    // about the forge rather than a missing repository, so it must not come
    // back as RepoNotFound.
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/stacks",
        get(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"message": "Not Found"})),
            )
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let err = provider.list_stacks(&origin(), None).await.unwrap_err();
    assert!(matches!(err, RemoteError::StacksUnsupported), "{err:?}");
}

#[tokio::test]
async fn create_stack_posts_bottom_to_top_numbers() {
    let seen: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/stacks",
        post(move |body: Json<serde_json::Value>| {
            let state = state.clone();
            async move {
                *state.lock().unwrap() = Some(body.0);
                (StatusCode::CREATED, Json(stack_json()))
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let stack = provider.create_stack(&origin(), &[6, 8]).await.unwrap();
    assert_eq!(stack.number, 42);
    assert_eq!(stack.members.len(), 2);
    let body = seen.lock().unwrap().clone().unwrap();
    assert_eq!(
        body,
        serde_json::json!({"pull_requests": [6, 8]}),
        "the members go up in order, bottom layer first"
    );
}

#[tokio::test]
async fn extend_stack_retries_conflicts_then_succeeds() {
    // 409 means the stack is being modified concurrently: the first attempt
    // loses the race, the retry wins.
    let calls = Arc::new(AtomicUsize::new(0));
    let state = calls.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/stacks/42/add",
        post(move || {
            let state = state.clone();
            async move {
                let previous = state.fetch_add(1, Ordering::SeqCst);
                if previous == 0 {
                    (
                        StatusCode::CONFLICT,
                        Json(serde_json::json!({"message": "Stack is being modified"})),
                    )
                        .into_response()
                } else {
                    (StatusCode::OK, Json(stack_json())).into_response()
                }
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let stack = provider.extend_stack(&origin(), 42, &[9]).await.unwrap();
    assert_eq!(stack.number, 42);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the conflicted attempt plus the one that succeeded"
    );
}

#[tokio::test]
async fn extend_stack_gives_up_after_three_conflicts() {
    let calls = Arc::new(AtomicUsize::new(0));
    let state = calls.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/stacks/42/add",
        post(move || {
            let state = state.clone();
            async move {
                state.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({"message": "Stack is being modified"})),
                )
            }
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let err = provider
        .extend_stack(&origin(), 42, &[9])
        .await
        .unwrap_err();
    match err {
        RemoteError::Api {
            status, message, ..
        } => {
            assert_eq!(status, 409);
            assert_eq!(message, "Stack is being modified");
        }
        other => panic!("expected an Api 409, got {other:?}"),
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "three attempts in total, then the conflict is surfaced"
    );
}

#[tokio::test]
async fn dissolve_stack_accepts_200_and_204() {
    // 204 means every member left the stack; 200 carries whatever remains
    // when some members are locked. Both are a successful dissolve as far as
    // this client is concerned.
    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/stacks/42/unstack",
            post(|| async { (StatusCode::OK, Json(stack_json())) }),
        )
        .route(
            "/repos/acme/brand-knowledge/stacks/43/unstack",
            post(|| async { StatusCode::NO_CONTENT }),
        );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    provider.dissolve_stack(&origin(), 42).await.unwrap();
    provider.dissolve_stack(&origin(), 43).await.unwrap();
}

#[tokio::test]
async fn create_stack_422_surfaces_githubs_message() {
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/stacks",
        post(|| async {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({
                    "message": "Pull requests must form a stack: each base ref must match the head ref below it",
                })),
            )
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let err = provider.create_stack(&origin(), &[6, 8]).await.unwrap_err();
    match err {
        RemoteError::Api {
            status, message, ..
        } => {
            assert_eq!(status, 422);
            assert!(
                message.contains("must form a stack"),
                "GitHub's own words reach the caller: {message}"
            );
        }
        other => panic!("expected an Api 422, got {other:?}"),
    }
}

#[tokio::test]
async fn extend_stack_404_names_the_missing_stack() {
    // A path carrying a concrete stack number 404s when THAT stack is gone -
    // somebody dissolved it on the website - which says nothing about
    // whether the forge serves stacks at all. Reading it as
    // StacksUnsupported would strand the caller on the fallback path; the
    // caller wants the status, so it can rebuild the stack.
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/stacks/42/add",
        post(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"message": "Not Found"})),
            )
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let err = provider
        .extend_stack(&origin(), 42, &[9])
        .await
        .unwrap_err();
    assert!(
        matches!(err, RemoteError::Api { status: 404, .. }),
        "{err:?}"
    );
}

#[tokio::test]
async fn dissolve_stack_404_names_the_missing_stack() {
    // Same reading, and the caller treats it as "already dissolved".
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/stacks/42/unstack",
        post(|| async {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"message": "Not Found"})),
            )
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), None);

    let err = provider.dissolve_stack(&origin(), 42).await.unwrap_err();
    assert!(
        matches!(err, RemoteError::Api { status: 404, .. }),
        "{err:?}"
    );
}

// --- what GitHub said --------------------------------------------------------

/// A writer into a shared buffer, for a scoped `fmt` subscriber.
struct SharedSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for SharedSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A host that never resolves (`.invalid` is reserved for that), so the
/// request fails before it leaves this machine. The error names the host and
/// the DNS failure, and never the path or a query string.
#[tokio::test]
async fn a_dns_failure_keeps_its_cause() {
    let provider = GitHubProvider::new(
        Some("http://crystalline-test.invalid".to_string()),
        Some("tok-secret".to_string()),
    );
    let err = provider.list_open_proposals(&origin()).await.unwrap_err();
    let RemoteError::Offline { host, cause } = &err else {
        panic!("expected Offline, got {err:?}");
    };
    assert_eq!(host, "crystalline-test.invalid");
    assert!(cause.contains("dns"), "{cause}");
    let text = err.to_string();
    assert!(
        text.starts_with("Could not reach GitHub at crystalline-test.invalid: "),
        "{text}"
    );
    assert!(
        text.ends_with(". Check this server's network, proxy and TLS settings."),
        "{text}"
    );
    assert!(!text.contains('?'), "no query string: {text}");
    assert!(!text.contains("/repos"), "no path: {text}");
    assert!(!text.contains("tok-secret"), "no token: {text}");
}

/// Every mapped error answer keeps GitHub's status, its message and the
/// `x-github-request-id` that GitHub support asks for.
#[tokio::test]
async fn an_error_answer_keeps_status_message_and_github_request_id() {
    fn answer(status: StatusCode, id: &'static str, message: &'static str) -> Response {
        (
            status,
            [("x-github-request-id", id)],
            Json(serde_json::json!({ "message": message })),
        )
            .into_response()
    }
    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/git/ref/heads/main",
            get(|| async {
                answer(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "AAAA:1",
                    "Validation Failed",
                )
            }),
        )
        .route(
            "/repos/acme/brand-knowledge/pulls",
            get(|| async { answer(StatusCode::NOT_FOUND, "BBBB:2", "Not Found") }),
        )
        .route(
            "/user",
            get(|| async { answer(StatusCode::UNAUTHORIZED, "CCCC:3", "Bad credentials") }),
        );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), Some("tok".to_string()));

    match provider.branch_head(&origin(), None).await.unwrap_err() {
        RemoteError::Api {
            status,
            message,
            request_id,
        } => {
            assert_eq!(status, 422);
            assert_eq!(message, "Validation Failed");
            assert_eq!(request_id.as_deref(), Some("AAAA:1"));
        }
        other => panic!("expected Api, got {other:?}"),
    }

    let missing = provider.list_open_proposals(&origin()).await.unwrap_err();
    assert!(
        matches!(missing, RemoteError::RepoNotFound { .. }),
        "{missing:?}"
    );
    let said = missing.github_answer().expect("the 404 keeps its answer");
    assert_eq!(said.status, 404);
    assert_eq!(said.message, "Not Found");
    assert_eq!(said.request_id.as_deref(), Some("BBBB:2"));

    let expired = provider.current_user().await.unwrap_err();
    assert!(
        matches!(expired, RemoteError::AuthExpired { .. }),
        "{expired:?}"
    );
    let said = expired.github_answer().expect("the 401 keeps its answer");
    assert_eq!(said.status, 401);
    assert_eq!(said.message, "Bad credentials");
    assert_eq!(said.request_id.as_deref(), Some("CCCC:3"));
}

/// An error answer is one WARN line that carries what an operator needs:
/// the method, the path without its query string, the status, GitHub's
/// message, its request id and the rate limit it reported.
#[tokio::test]
async fn an_error_answer_logs_one_warn_line_with_the_request_id() {
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls",
        get(|| async {
            (
                StatusCode::BAD_GATEWAY,
                [
                    ("x-github-request-id", "DDDD:4"),
                    ("x-ratelimit-remaining", "4999"),
                    ("x-ratelimit-resource", "core"),
                ],
                Json(serde_json::json!({ "message": "Server Error" })),
            )
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), Some("tok-secret".to_string()));

    let written = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || SharedSink(sink.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let err = provider.list_open_proposals(&origin()).await.unwrap_err();
    assert!(
        matches!(err, RemoteError::Api { status: 502, .. }),
        "{err:?}"
    );

    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("GitHub answered an error"))
        .collect();
    assert_eq!(lines.len(), 1, "{text}");
    let line = lines[0];
    assert!(line.contains("WARN"), "{line}");
    assert!(line.contains("method=GET"), "{line}");
    assert!(
        line.contains("path=/repos/acme/brand-knowledge/pulls "),
        "{line}"
    );
    assert!(line.contains("status=502"), "{line}");
    assert!(line.contains("github_message=Server Error"), "{line}");
    assert!(line.contains("github_request_id=\"DDDD:4\""), "{line}");
    assert!(line.contains("ratelimit_remaining=\"4999\""), "{line}");
    assert!(line.contains("ratelimit_resource=\"core\""), "{line}");
    assert!(!line.contains('?'), "no query string: {line}");
    assert!(!line.contains("tok-secret"), "no token: {line}");
}

/// Inside a background job that keeps its own record of failures, an error
/// answer is logged at DEBUG: the job's own WARN carries the same facts once,
/// not on every poll.
#[tokio::test]
async fn an_error_answer_inside_a_background_job_is_logged_at_debug() {
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/pulls",
        get(|| async {
            (
                StatusCode::BAD_GATEWAY,
                [("x-github-request-id", "EEEE:5")],
                Json(serde_json::json!({ "message": "Server Error" })),
            )
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), Some("tok-secret".to_string()));

    let written = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || SharedSink(sink.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let err =
        crystalline_remote::github::answers_logged_quietly(provider.list_open_proposals(&origin()))
            .await
            .unwrap_err();
    assert!(
        matches!(err, RemoteError::Api { status: 502, .. }),
        "{err:?}"
    );
    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    assert!(!text.contains("WARN"), "{text}");
    let line = text
        .lines()
        .find(|line| line.contains("GitHub answered an error"))
        .unwrap_or_else(|| panic!("the answer is still logged: {text}"));
    assert!(line.contains("DEBUG"), "{line}");
    assert!(line.contains("github_request_id=\"EEEE:5\""), "{line}");

    // Outside the scope the same answer is a WARN again.
    let _ = provider.list_open_proposals(&origin()).await;
    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    assert!(text.contains("WARN"), "{text}");
}

/// Two answers that say "already gone" are normal and write no WARN line:
/// a branch GitHub already deleted (422 "Reference does not exist") and a
/// stack that is already dissolved (404).
#[tokio::test]
async fn an_already_gone_answer_writes_no_warn_line() {
    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/git/refs/heads/crystalline-share-1",
            delete(|| async {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(serde_json::json!({ "message": "Reference does not exist" })),
                )
            }),
        )
        .route(
            "/repos/acme/brand-knowledge/stacks/7/unstack",
            post(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(serde_json::json!({ "message": "Not Found" })),
                )
            }),
        );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), Some("tok".to_string()));

    let written = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || SharedSink(sink.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    provider
        .delete_branch(&origin(), "crystalline-share-1")
        .await
        .expect("a branch that is already gone is deleted");
    let dissolved = provider.dissolve_stack(&origin(), 7).await.unwrap_err();
    assert!(
        matches!(dissolved, RemoteError::Api { status: 404, .. }),
        "{dissolved:?}"
    );

    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    assert!(!text.contains("WARN"), "{text}");
}

/// A 422 from a branch delete that does not say the ref is gone is a real
/// refusal: it fails and writes its WARN line.
#[tokio::test]
async fn another_422_on_a_branch_delete_still_warns_and_fails() {
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/git/refs/heads/crystalline-share-1",
        delete(|| async {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "message": "Cannot delete a protected branch" })),
            )
        }),
    );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base), Some("tok".to_string()));

    let written = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || SharedSink(sink.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let err = provider
        .delete_branch(&origin(), "crystalline-share-1")
        .await
        .unwrap_err();
    assert!(
        matches!(err, RemoteError::Api { status: 422, .. }),
        "{err:?}"
    );
    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    let warns: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("WARN") && line.contains("GitHub answered an error"))
        .collect();
    assert_eq!(warns.len(), 1, "{text}");
    assert!(warns[0].contains("status=422"), "{text}");
}

/// A server that answers the tarball and the file reads with a redirect to
/// a download URL holding a token, as GitHub does for a private repository,
/// and then cuts the download: it promises more bytes than it sends.
async fn spawn_cut_download() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let answer = if head.starts_with("GET /download") {
                    "HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Length: 100000\r\n\r\npartial"
                        .to_string()
                } else {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr}/download?token=secret-download-token\r\nContent-Length: 0\r\n\r\n"
                    )
                };
                let _ = socket.write_all(answer.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

/// A cut download is a fault (status 0), and neither the error nor a log
/// line names the redirect's URL with its temporary token.
#[tokio::test]
async fn a_cut_download_names_no_token() {
    let base = spawn_cut_download().await;
    let provider = GitHubProvider::new(Some(base), None);

    let written = Arc::new(Mutex::new(Vec::<u8>::new()));
    let sink = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || SharedSink(sink.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let tarball = provider.tarball(&origin(), "deadbeef").await.unwrap_err();
    let file = provider
        .read_file(&origin(), "main", "a.md")
        .await
        .unwrap_err();
    for err in [&tarball, &file] {
        assert!(
            matches!(err, RemoteError::Api { status: 0, .. }),
            "a cut body read is a fault: {err:?}"
        );
        assert!(!err.to_string().contains("token"), "{err}");
        assert!(!format!("{err:?}").contains("token"), "{err:?}");
        assert!(err.to_string().contains("body"), "{err}");
    }
    let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
    assert!(!text.contains("secret-download-token"), "{text}");
}

// --- file_commits ------------------------------------------------------------

/// A commits endpoint answering `status` with `body`, recording the raw and
/// the decoded query of the last request and counting the requests.
#[derive(Default, Clone)]
struct CommitsSeen {
    requests: usize,
    raw: String,
    params: HashMap<String, String>,
}

async fn commits_fake(
    status: StatusCode,
    headers: &'static [(&'static str, &'static str)],
    body: serde_json::Value,
) -> (String, Arc<Mutex<CommitsSeen>>) {
    let seen: Arc<Mutex<CommitsSeen>> = Arc::default();
    let state = seen.clone();
    let app = Router::new().route(
        "/repos/acme/brand-knowledge/commits",
        get(
            move |RawQuery(raw): RawQuery, Query(params): Query<HashMap<String, String>>| {
                let state = state.clone();
                let body = body.clone();
                async move {
                    {
                        let mut seen = state.lock().unwrap();
                        seen.requests += 1;
                        seen.raw = raw.unwrap_or_default();
                        seen.params = params;
                    }
                    let mut response = (status, Json(body)).into_response();
                    for (name, value) in headers {
                        response.headers_mut().insert(*name, value.parse().unwrap());
                    }
                    response
                }
            },
        ),
    );
    (spawn(app).await, seen)
}

#[tokio::test]
async fn file_commits_encodes_the_path_and_the_ref_once_and_asks_one_page() {
    let (base, seen) = commits_fake(StatusCode::OK, &[], serde_json::json!([])).await;
    let provider = GitHubProvider::new(Some(base), None);

    let path = "team/eng/R&D #1 100% sure?/caf\u{e9}+a%20b.md";
    let commits = provider
        .file_commits(&origin(), "release/2026 q3&x", path, 3, 25)
        .await
        .unwrap();
    assert_eq!(commits, Vec::new(), "no commit on a path is an empty list");

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.requests, 1, "one call for one page");
    let expected: HashMap<String, String> = [
        ("sha", "release/2026 q3&x"),
        ("path", path),
        ("page", "3"),
        ("per_page", "25"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    assert_eq!(seen.params, expected, "{}", seen.raw);
    assert!(
        !seen.raw.contains(' ') && !seen.raw.contains('#'),
        "{}",
        seen.raw
    );
}

#[tokio::test]
async fn file_commits_maps_authors_with_and_without_an_account() {
    let item = |sha: &str, account: serde_json::Value| {
        serde_json::json!({
            "sha": sha,
            "commit": {
                "author": {"name": "Ada Author", "date": "2026-11-02T09:30:00Z"},
                "committer": {"name": "Bot", "date": "2026-11-03T10:00:00Z"},
                "message": "Edit the note\n\nWith a body.",
            },
            "author": account,
        })
    };
    let mut nameless = item("d4", serde_json::Value::Null);
    nameless["commit"]["author"] = serde_json::Value::Null;
    let (base, _seen) = commits_fake(
        StatusCode::OK,
        &[],
        serde_json::json!([
            item("a1", serde_json::json!({"login": "ada"})),
            item("b2", serde_json::Value::Null),
            item("c3", serde_json::json!({})),
            nameless,
        ]),
    )
    .await;
    let provider = GitHubProvider::new(Some(base), None);

    let commits = provider
        .file_commits(&origin(), "main", "a.md", 1, 30)
        .await
        .unwrap();
    let expected = |sha: &str| FileCommit {
        sha: sha.to_string(),
        at: "2026-11-02T09:30:00Z".to_string(),
        author_name: Some("Ada Author".to_string()),
        message: "Edit the note\n\nWith a body.".to_string(),
    };
    assert_eq!(
        commits,
        vec![
            expected("a1"),
            expected("b2"),
            expected("c3"),
            FileCommit {
                at: String::new(),
                author_name: None,
                ..expected("d4")
            },
        ]
    );
}

#[tokio::test]
async fn file_commits_reports_errors_as_the_other_reads_do() {
    let not_found = serde_json::json!({"message": "Not Found"});
    let (base, _) = commits_fake(StatusCode::NOT_FOUND, &[], not_found).await;
    let err = GitHubProvider::new(Some(base), None)
        .file_commits(&origin(), "main", "a.md", 1, 30)
        .await
        .unwrap_err();
    assert!(matches!(err, RemoteError::RepoNotFound { .. }), "{err:?}");

    let empty = serde_json::json!({"message": "Git Repository is empty."});
    let (base, _) = commits_fake(StatusCode::CONFLICT, &[], empty).await;
    let err = GitHubProvider::new(Some(base), None)
        .file_commits(&origin(), "main", "a.md", 1, 30)
        .await
        .unwrap_err();
    assert!(
        matches!(err, RemoteError::Api { status: 409, .. }),
        "{err:?}"
    );

    let limited = serde_json::json!({"message": "rate limit exceeded"});
    let (base, seen) = commits_fake(
        StatusCode::FORBIDDEN,
        &[
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "4102444800"),
        ],
        limited,
    )
    .await;
    let err = GitHubProvider::new(Some(base), None)
        .file_commits(&origin(), "main", "a.md", 1, 30)
        .await
        .unwrap_err();
    assert!(matches!(err, RemoteError::RateLimited { .. }), "{err:?}");
    assert_eq!(seen.lock().unwrap().requests, 1);
}

// --- metrics -------------------------------------------------------------

fn record_metrics() -> metrics::testing::Recording {
    metrics::testing::record_all(metrics::Options { domains: false })
}

/// Every measured request, as in `GET enterprise 200`: the values of its tags,
/// with the name in front of the one that is an error.
fn measured(recording: &metrics::testing::Recording) -> Vec<String> {
    let points = recording.points("http.client.request.duration");
    let told = points.iter().map(|point| {
        let tags = point.tags.iter().map(|(name, value)| match *name {
            "error.type" => format!("error.type={value}"),
            _ => value.clone(),
        });
        tags.collect::<Vec<_>>().join(" ")
    });
    told.collect()
}

/// The remaining requests as a sending would read them now.
fn rate_limits(recording: &metrics::testing::Recording) -> Vec<(String, f64)> {
    let points = recording.points("crystalline.github.rate_limit.remaining");
    let told = points.into_iter().map(|point| {
        let [(_, resource)] = &point.tags[..] else {
            panic!("one tag: {point:?}");
        };
        (resource.clone(), point.value)
    });
    told.collect()
}

/// A server whose `GET /user` answers `answers` in turn: a status and headers.
async fn user_fake(answers: Vec<(u16, Vec<(&'static str, &'static str)>)>) -> String {
    let answers = Arc::new(Mutex::new(answers.into_iter()));
    let app = Router::new().route(
        "/user",
        get(move || {
            let (status, headers) = answers.lock().unwrap().next().expect("one more answer");
            async move {
                let mut response = Json(serde_json::json!({"login": "ada"})).into_response();
                *response.status_mut() = StatusCode::from_u16(status).unwrap();
                for (name, value) in headers {
                    response.headers_mut().insert(name, value.parse().unwrap());
                }
                response
            }
        }),
    );
    spawn(app).await
}

/// A 404 is an answer and no error. The time ends with the headers, and
/// nothing in any metric says which server, repository or branch was asked.
#[tokio::test]
async fn a_request_is_measured_without_where_it_went() {
    let recording = record_metrics();
    let slow = std::time::Duration::from_millis(50);
    let app = Router::new()
        .route(
            "/repos/acme/brand-knowledge/git/ref/heads/share",
            get(move || async move {
                tokio::time::sleep(slow).await;
                StatusCode::NOT_FOUND
            }),
        )
        .route(
            "/repos/acme/brand-knowledge/git/refs/heads/share",
            delete(|| async { StatusCode::NO_CONTENT }),
        );
    let base = spawn(app).await;
    let provider = GitHubProvider::new(Some(base.clone()), None);
    assert_eq!(provider.branch_ref(&origin(), "share").await.unwrap(), None);
    provider.delete_branch(&origin(), "share").await.unwrap();

    assert_eq!(
        measured(&recording),
        ["GET enterprise 404", "DELETE enterprise 204"]
    );
    let took = recording.points("http.client.request.duration")[0].value;
    assert!((slow.as_secs_f64()..60.0).contains(&took), "{took}");

    let port = base.rsplit(':').next().unwrap();
    for spec in metrics::SPECS {
        for point in recording.points(spec.name) {
            for (name, value) in &point.tags {
                for secret in ["127.0.0.1", port, "acme", "brand", "share"] {
                    assert!(!value.contains(secret), "{}: {name}={value}", spec.name);
                }
            }
        }
    }
}

/// The host comes from the URL and not from the address behind it. The names
/// of GitHub lead to this machine here, and no proxy is asked.
#[tokio::test]
async fn a_request_to_github_is_told_apart_from_one_to_another_host() {
    let recording = record_metrics();
    let base = user_fake(vec![(200, vec![]), (200, vec![])]).await;
    let address: std::net::SocketAddr = base.strip_prefix("http://").unwrap().parse().unwrap();
    let hosts = ["api.github.com", "api.github.com.example.org"];
    for host in hosts {
        let client = reqwest::Client::builder()
            .no_proxy()
            .resolve(host, address)
            .build()
            .unwrap();
        let url = format!("http://{host}:{}", address.port());
        let provider = GitHubProvider::with_client(client, Some(url), None);
        assert_eq!(provider.current_user().await.unwrap(), "ada");
    }
    assert_eq!(
        measured(&recording),
        ["GET github.com 200", "GET enterprise 200"]
    );
}

#[tokio::test]
async fn a_request_without_an_answer_names_why() {
    let recording = record_metrics();
    let app = Router::new()
        .route(
            "/silent/user",
            get(|| async { std::future::pending::<StatusCode>().await }),
        )
        .route(
            "/round/user",
            get(|| async { axum::response::Redirect::temporary("/round/user") }),
        );
    let base = spawn(app).await;
    // Takes the request and hangs up.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rude = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut some = [0u8; 16];
            let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut some).await;
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);

    // Only the silent server may run into its limit. Windows tries a refused
    // connection on this machine again for about two seconds.
    let short = std::time::Duration::from_millis(500);
    let long = std::time::Duration::from_secs(30);
    for (url, limit) in [
        (format!("{base}/silent"), short),
        (closed, long),
        (rude, long),
    ] {
        let client = reqwest::Client::builder().timeout(limit).build().unwrap();
        let provider = GitHubProvider::with_client(client, Some(url), None);
        let error = provider.current_user().await.unwrap_err();
        assert!(matches!(error, RemoteError::Offline { .. }), "{error:?}");
    }
    let provider = GitHubProvider::new(Some(format!("{base}/round")), None);
    let error = provider.current_user().await.unwrap_err();
    assert!(
        matches!(error, RemoteError::Api { status: 301, .. }),
        "{error:?}"
    );
    assert_eq!(
        measured(&recording),
        [
            "GET enterprise error.type=timeout",
            "GET enterprise error.type=connect",
            "GET enterprise error.type=_OTHER",
            "GET enterprise error.type=redirect",
        ]
    );
    assert_eq!(rate_limits(&recording), []);
}

/// A limit that is waited out makes two requests out of one call.
#[tokio::test]
async fn each_try_is_one_measured_request() {
    let recording = record_metrics();
    let base = user_fake(vec![(429, vec![("retry-after", "0")]), (200, vec![])]).await;
    let provider = GitHubProvider::new(Some(base), None);
    assert_eq!(provider.current_user().await.unwrap(), "ada");
    assert_eq!(
        measured(&recording),
        ["GET enterprise 429", "GET enterprise 200"]
    );
}

/// A server that says when `GET /user` came and answers it once it may.
async fn held_user_fake() -> (
    GitHubProvider,
    tokio::sync::mpsc::UnboundedReceiver<()>,
    Arc<tokio::sync::Semaphore>,
) {
    let (asked, arrived) = tokio::sync::mpsc::unbounded_channel();
    let answer = Arc::new(tokio::sync::Semaphore::new(0));
    let may = answer.clone();
    let app = Router::new().route(
        "/user",
        get(move || {
            asked.send(()).unwrap();
            let may = may.clone();
            async move {
                may.acquire().await.unwrap().forget();
                Json(serde_json::json!({"login": "ada"}))
            }
        }),
    );
    let provider = GitHubProvider::new(Some(spawn(app).await), None);
    (provider, arrived, answer)
}

/// Lets `time` pass on tokio's clock without waiting for it.
async fn let_pass(time: std::time::Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

/// A caller that leaves early says nothing about GitHub. One that waited for
/// four seconds left because GitHub was slow.
#[tokio::test]
async fn a_request_its_caller_gives_up_is_a_timeout_once_it_was_slow() {
    let recording = record_metrics();
    let (provider, mut arrived, _answer) = held_user_fake().await;
    // The real time until the request arrived counts too, so the early ones
    // stay well under the four seconds.
    for (seconds, expected) in [
        (0, vec![]),
        (2, vec![]),
        (4, vec!["GET enterprise error.type=timeout"]),
    ] {
        let mut call = provider.current_user();
        tokio::select! {
            answer = &mut call => panic!("nobody answers: {answer:?}"),
            arrived = arrived.recv() => arrived.unwrap(),
        }
        let_pass(std::time::Duration::from_secs(seconds)).await;
        drop(call);
        assert_eq!(measured(&recording), expected, "after {seconds} s");
    }
    let took = recording.points("http.client.request.duration")[0].value;
    assert!((4.0..60.0).contains(&took), "{took}");
}

#[tokio::test]
async fn a_slow_answer_is_measured_once() {
    let recording = record_metrics();
    let (provider, mut arrived, answer) = held_user_fake().await;
    let mut call = provider.current_user();
    tokio::select! {
        answer = &mut call => panic!("not yet: {answer:?}"),
        arrived = arrived.recv() => arrived.unwrap(),
    }
    let_pass(std::time::Duration::from_secs(5)).await;
    answer.add_permits(1);
    assert_eq!(call.await.unwrap(), "ada");
    assert_eq!(measured(&recording), ["GET enterprise 200"]);
}

/// The panic drops the request, and that is not GitHub's doing.
#[tokio::test]
async fn a_request_dropped_by_a_panic_is_not_measured() {
    let recording = record_metrics();
    let (provider, mut arrived, _answer) = held_user_fake().await;
    let task = tokio::spawn(async move {
        let mut call = provider.current_user();
        tokio::select! {
            answer = &mut call => panic!("nobody answers: {answer:?}"),
            arrived = arrived.recv() => arrived.unwrap(),
        }
        let_pass(std::time::Duration::from_secs(5)).await;
        std::panic::panic_any("the caller panics");
    });
    let panic = task.await.unwrap_err().into_panic();
    assert_eq!(panic.downcast_ref(), Some(&"the caller panics"));
    assert_eq!(measured(&recording), Vec::<String>::new());
}

/// Every answer tells what is left, also one that went well. The lowest number
/// is told once, and headers that say nothing change nothing.
#[tokio::test]
async fn an_answer_tells_what_is_left_of_the_rate_limit() {
    const LEFT: &str = "x-ratelimit-remaining";
    const OF: &str = "x-ratelimit-resource";
    let recording = record_metrics();
    let base = user_fake(vec![
        (200, vec![(LEFT, "40"), (OF, "core")]),
        (404, vec![(LEFT, "12"), (OF, "core")]),
        (200, vec![(LEFT, "30"), (OF, "core")]),
        (200, vec![(LEFT, "9"), (OF, "integration_manifest")]),
        (200, vec![]),
        (200, vec![(OF, "core")]),
        (200, vec![(LEFT, "3")]),
        (200, vec![(LEFT, "many"), (OF, "core")]),
        (200, vec![(LEFT, "-1"), (OF, "core")]),
        (200, vec![(LEFT, "30"), (OF, "core")]),
    ])
    .await;
    let provider = GitHubProvider::new(Some(base), None);
    let left = |resource: &str, left: f64| (resource.to_string(), left);

    for _ in 0..4 {
        let _ = provider.current_user().await;
    }
    assert_eq!(
        rate_limits(&recording),
        [left("core", 12.0), left("other", 9.0)]
    );
    for _ in 0..5 {
        provider.current_user().await.unwrap();
    }
    assert_eq!(rate_limits(&recording), []);
    provider.current_user().await.unwrap();
    assert_eq!(rate_limits(&recording), [left("core", 30.0)]);
}

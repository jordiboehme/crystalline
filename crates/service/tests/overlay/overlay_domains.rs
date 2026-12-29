//! What survives, and what must not, when the index a draft lives in is
//! destroyed or its domain ends.
//!
//! An overlay entry is one actor's private draft of a path in a shared domain.
//! It is a full `engram` row carrying that actor's key and it is primary data:
//! nothing on disk says it exists, so a rebuild from the files - the answer to
//! every other index problem - cannot bring it back. The overlay journal under
//! the state directory is the copy that can, and these tests are what say it
//! does.
//!
//! The write verbs do not journal yet (that is Task 4), so every test here
//! writes the row and its mirror by hand, exactly as the verbs will: one
//! `upsert_overlay` beside one `overlay_journal::journal_write`.

use std::path::PathBuf;
use std::sync::Arc;

use crystalline_core::config::{
    AuthConfig, DomainEntry, GitHubConfig, GlobalConfig, OriginConfig, ResponseFormat, ReviewMode,
    ServiceConfig,
};
use crystalline_core::parse_engram;
use crystalline_index::{DomainKind, EngramRecord, FileStamp, Store, StoreLock, TursoStore};
use crystalline_remote::ops::DiscardTarget;
use crystalline_service::collab::session::CollabSessions;
use crystalline_service::daemon::http_router;
use crystalline_service::engine::ConfigureAction;
use crystalline_service::overlay_journal;
use crystalline_service::params::{DeleteParams, EditParams, ReadParams, WriteParams};
use crystalline_service::rest::{AuthStore, Role};
use crystalline_service::{Engine, Scope, ShareActor, SimilarProbe};
use crystalline_service::{FoldChoice, ReviewModeConfirm};
use yrs::sync::{Message, MessageReader, SyncMessage};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, ReadTxn, Text, Transact, Update};

// Both carry the team marker, as every team repository does after its first
// share from 0.30.0 on, so a share here carries exactly the drafts a
// scenario makes.
const MANIFEST: &str = "---\ntype: manifest\ntitle: team\nteam: github\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# team\n\n## Scope\n\n- The shared domain\n\n## When to Use\n\n- Route here for team work\n";
/// The same MANIFEST, declaring that a share of this domain commits straight
/// onto the connected branch instead of opening a proposal for review.
const MANIFEST_DIRECT: &str = "---\ntype: manifest\ntitle: team\nteam: github\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\nsharing: direct\n---\n\n# team\n\n## Scope\n\n- The shared domain\n\n## When to Use\n\n- Route here for team work\n";
/// The base engram: what the domain's files on disk say exists.
const PLAN: &str = "---\ntype: engram\ntitle: Plan\npermalink: plan\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-02\n---\n\n# Plan\n\n- [decision] the plan as the team has it #team\n";
/// Alice's draft of the same path: her private rewrite of it.
const ALICE_DRAFT: &str = "---\ntype: engram\ntitle: Plan\npermalink: plan\ntags:\n  - team\nstatus: draft\nrecorded_at: 2026-01-03\n---\n\n# Plan\n\n- [decision] the plan as alice would have it #team\n";
/// Two engrams on one topic, for the capture advisory: the draft a receipt is
/// about and the base engram the team already has beside it. The marker words
/// are the ones `crate::support::TopicEmbedder` reads, so "a neighbour appears" is a
/// deterministic fact rather than a hash collision.
const RETRY_BODY: &str = "- [decision] the retry queue doubles its backoff on every failure #team\n- [decision] a dead-letter ttl bounds how long a retry waits #team";
const RETRY_NEIGHBOUR: &str = "---\ntype: engram\ntitle: Retry backoff lesson\npermalink: retry-backoff-lesson\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-02\n---\n\n# Retry backoff lesson\n\n- [decision] retries wait on a backoff that doubles each time #team\n- [decision] the dead-letter ttl is the bound on a stuck retry #team\n";

/// A base engram on the drafts' own topic: what an authenticated search must
/// keep answering with whoever is asking.
const LEDGER: &str = "---\ntype: engram\ntitle: Nightly ledger\npermalink: nightly-ledger\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-02\n---\n\n# Nightly ledger\n\n- [fact] the ledger reconciles nightly #team\n";

/// A draft of a path no file holds: the sharp case, since nothing on disk
/// could ever bring it back.
const ALICE_NEW: &str = "---\ntype: engram\ntitle: Fresh\npermalink: fresh\ntags:\n  - team\nstatus: draft\nrecorded_at: 2026-01-03\n---\n\n# Fresh\n\n- [idea] a page only alice has #team\n- relates_to [[Plan]]\n";

/// One engine over one temp directory, with everything a test here needs to
/// act as the write verbs will.
struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    engine: Arc<Engine>,
    store: Arc<StoreLock<dyn Store>>,
    state: PathBuf,
    /// Where this engine keeps its per-domain origin state, so a test can
    /// record a base snapshot the way a first pull would have.
    origins: PathBuf,
    /// The forge this engine shares against, on a fixture that carries an
    /// origin: the same handle `with_origin_provider` was given, so a test can
    /// arm it and read back what a share actually called.
    forge: Option<Arc<crate::support::MockProvider>>,
}

/// A file domain `team` (MANIFEST + plan.md), synced, with the state directory
/// inside the temp dir so no journal write or sweep can reach the real one.
async fn fixture() -> Fixture {
    fixture_with_state_dir(true).await
}

/// The same, with the choice of whether the engine is told where its state
/// directory is. `false` is only ever used by the test that pins what an engine
/// without one may do, which is nothing.
async fn fixture_with_state_dir(pinned: bool) -> Fixture {
    build_fixture(MANIFEST, pinned, false, None, false, false).await
}

/// The same domain, in review mode: every write by every actor joins that
/// actor's own draft and the folder on disk goes on saying what the team
/// reviewed.
///
/// Review mode is written straight into the configuration here. Turning it on
/// through a verb - with its origin requirement, its dirty-tree refusal and its
/// per-actor fold on the way out - is Task 7's; this task is what the mode
/// *does* once a domain carries it, so a fixture that had to satisfy the
/// enabling gates would be testing those gates instead.
async fn review_fixture() -> Fixture {
    build_fixture(MANIFEST, true, true, None, false, false).await
}

/// A team domain with a GitHub origin and a base snapshot that says exactly
/// what is on disk: the state enabling review mode insists on. Not in review
/// mode yet - turning it on is what the tests built on this do.
async fn origin_fixture() -> Fixture {
    build_fixture(MANIFEST, true, false, None, false, true).await
}

/// The same team domain, already in review mode, for the tests that ask what a
/// domain in review mode reports about its own working tree.
async fn reviewed_origin_fixture() -> Fixture {
    build_fixture(MANIFEST, true, true, None, false, true).await
}

/// The reviewed team domain whose MANIFEST declares `sharing: direct`.
async fn reviewed_direct_origin_fixture() -> Fixture {
    build_fixture(MANIFEST_DIRECT, true, true, None, false, true).await
}

/// The review-mode domain with a deterministic embedding provider behind it,
/// which is what the capture advisory needs to find anything at all: with no
/// provider the probe returns early and a test asserting `similar` would be
/// asserting nothing.
async fn review_fixture_with_provider() -> Fixture {
    build_fixture(
        MANIFEST,
        true,
        true,
        Some(Arc::new(crate::support::TopicEmbedder)),
        false,
        false,
    )
    .await
}

/// The review-mode domain served over the production HTTP router with the MCP
/// gate on, which is the only way to ask a search question as somebody in
/// particular: the account is resolved at the door, and everything below it -
/// the scope, the actor, the rows a search is entitled to - follows from that
/// one resolution.
///
/// Hands back the fixture (whose temp directory has to outlive the server), the
/// address and the auth store, so a test can mint a personal token against the
/// very store the gate reads.
async fn served_review_instance() -> (Fixture, std::net::SocketAddr, Arc<AuthStore>) {
    let f = build_fixture(MANIFEST, true, true, None, true, false).await;
    let auth = Arc::new(AuthStore::open(&f.root.join("web-auth.db")).await.unwrap());
    let router = http_router(
        f.engine.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        &[],
        auth.clone(),
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (f, addr, auth)
}

async fn build_fixture(
    manifest: &str,
    pinned: bool,
    review: bool,
    provider: Option<Arc<dyn crystalline_index::EmbeddingProvider>>,
    auth: bool,
    origin: bool,
) -> Fixture {
    build_fixture_deciding(manifest, pinned, review, provider, auth, origin, false).await
}

/// [`build_fixture`], with the team domain decided "serve everything" in the
/// config before the engine is built when `decided` is set, so its skills
/// are served (an undecided domain serves none to anyone).
async fn build_fixture_deciding(
    manifest: &str,
    pinned: bool,
    review: bool,
    provider: Option<Arc<dyn crystalline_index::EmbeddingProvider>>,
    auth: bool,
    origin: bool,
    decided: bool,
) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let dir = root.join("team");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("MANIFEST.md"), manifest).unwrap();
    std::fs::write(dir.join("plan.md"), PLAN).unwrap();

    let mut cfg = GlobalConfig {
        domains_root: Some(root.join("domains-root")),
        ..GlobalConfig::default()
    };
    let mut entry = DomainEntry::file(dir);
    if review {
        entry.review = Some(ReviewMode::Overlay);
    }
    if decided {
        entry.provision = Some(crystalline_core::config::Provision::all());
    }
    if origin {
        // A team domain: enabling review mode needs one, because review with
        // no proposal flow behind it is a gate with no door. `github.enabled`
        // rides along so `origin_status` answers rather than refusing.
        entry.origin = Some(OriginConfig {
            repo: "acme/team".to_string(),
            path: None,
            branch: Some("main".to_string()),
            poll_secs: None,
        });
        cfg.github = Some(GitHubConfig {
            enabled: Some(true),
            ..GitHubConfig::default()
        });
    }
    cfg.domains.insert("team".to_string(), entry);
    if auth {
        // The MCP gate on, OAuth explicitly off (it would otherwise derive back
        // on), and plain JSON out so an assertion reads the hits rather than
        // the framing.
        cfg.auth = Some(AuthConfig {
            mcp: Some(true),
            oauth: Some(false),
            ..AuthConfig::default()
        });
        cfg.service = Some(ServiceConfig {
            response_format: Some(ResponseFormat::Json),
            ..ServiceConfig::default()
        });
    }
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();

    let state = root.join("state");
    let store: Arc<StoreLock<dyn Store>> =
        Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
    let engine = Engine::new(store.clone(), cfg, provider, Some(config_path));
    let engine = if pinned {
        engine.with_state_dir(state.clone())
    } else {
        engine
    };
    let origins = root.join("origins");
    let mut engine = engine.with_origins_dir(origins.clone());
    // The forge is injected wherever this fixture carries an origin, so no
    // status read here ever reaches this machine's own keychain or the network.
    let mut commit = String::new();
    let mut forge = None;
    if origin {
        let mock = Arc::new(crate::support::MockProvider::new());
        commit = mock.add_commit(std::collections::BTreeMap::from([(
            "MANIFEST.md".to_string(),
            manifest.as_bytes().to_vec(),
        )]));
        mock.set_branch("main", &commit);
        forge = Some(mock.clone());
        engine = engine.with_origin_provider(mock);
    }
    let engine = Arc::new(engine);
    engine.sync(None).await.unwrap();
    let f = Fixture {
        _tmp: tmp,
        root,
        engine,
        store,
        state,
        origins,
        forge,
    };
    if origin {
        f.snapshot_origin_at("team", &commit);
    }
    f
}

/// A record the way a write verb builds one for a draft that is on nobody's
/// disk: the full markdown in the `content` column, the way a virtual domain's
/// rows carry it (`Engine::index_markdown`'s `store_full`), because the row is
/// the only place a draft's document lives.
fn record(text: &str, path: &str) -> EngramRecord {
    let mut record = EngramRecord::from_engram(
        &parse_engram(text).unwrap(),
        path,
        FileStamp {
            mtime: 0,
            size: text.len() as u64,
            sha256: "0".repeat(64),
        },
    );
    record.content = text.to_string();
    record
}

impl Fixture {
    /// The domain's own folder, which is also the path its index row carries.
    fn domain_root(&self, domain: &str) -> PathBuf {
        self.root.join(domain)
    }

    /// The forge behind this fixture's origin.
    fn mock(&self) -> Arc<crate::support::MockProvider> {
        self.forge
            .clone()
            .expect("this fixture carries an origin and its forge")
    }

    /// Resolve a domain id the way every writer here does: with the row's own
    /// path and kind, so the upsert updates nothing.
    async fn domain_id(&self, store: &dyn Store, domain: &str) -> crystalline_index::DomainId {
        store
            .upsert_domain(
                domain,
                Some(&self.domain_root(domain).to_string_lossy()),
                DomainKind::File,
            )
            .await
            .unwrap()
    }

    /// Write one actor's draft the way the write verbs do: the record of
    /// where it started, the row and its mirror, in that order.
    async fn draft(&self, domain: &str, actor: &str, path: &str, text: &str) {
        self.record_start(domain, actor, path, false);
        let store = self.store.lock().await;
        let id = self.domain_id(&*store, domain).await;
        store
            .upsert_overlay(id, actor, &record(text, path))
            .await
            .unwrap();
        overlay_journal::journal_write(&self.state, domain, actor, path, text).unwrap();
    }

    /// The record of where `actor`'s row at `path` starts, as a write verb
    /// leaves it for a new row: the team's text there, as LF, when the base snapshot
    /// holds the path, else a new file; a tombstone names its own path either
    /// way. Left alone when a record stands, as a second write leaves it, and
    /// when the domain has no snapshot, where no verb writes one.
    fn record_start(&self, domain: &str, actor: &str, path: &str, tombstone: bool) {
        let snapshot = self.origins.join(domain);
        let Some(state) = crystalline_remote::state::OriginState::load(&snapshot).unwrap() else {
            return;
        };
        if crystalline_service::draft_start::load(&self.state, domain, actor, path)
            .unwrap()
            .is_some()
        {
            return;
        }
        let start = if state.files.contains_key(path) {
            crystalline_remote::state::read_base_file(&snapshot, path)
                .unwrap()
                .map(|bytes| {
                    crystalline_core::to_lf(&String::from_utf8(bytes).unwrap()).into_owned()
                })
        } else {
            None
        };
        crystalline_service::draft_start::save(
            &self.state,
            domain,
            actor,
            &crystalline_service::draft_start::DraftStart {
                path: path.to_string(),
                from: (tombstone || start.is_some()).then(|| path.to_string()),
                start,
                start_sha256: None,
                shared: None,
                merged_at: None,
                merging: None,
                settling: None,
            },
        )
        .unwrap();
    }

    /// Write one actor's deletion of a base path the same way.
    async fn tombstone(&self, domain: &str, actor: &str, path: &str) {
        self.record_start(domain, actor, path, true);
        let store = self.store.lock().await;
        let id = self.domain_id(&*store, domain).await;
        let mut rec = record(PLAN, path);
        rec.tombstone = true;
        // A tombstone answers to no address, so its permalink column carries
        // the row's own identity in this actor's dimension: its path. That is
        // what `overlay_journal::tombstone_record` and `write_overlay_tombstone`
        // both write, and a helper that wrote anything else would let a test
        // pass against a shape no verb produces (Task 4's deviation 3).
        rec.permalink = path.to_string();
        store.upsert_overlay(id, actor, &rec).await.unwrap();
        overlay_journal::journal_tombstone(&self.state, domain, actor, path).unwrap();
    }

    /// Write one actor's draft FILE: an attachment written in review mode,
    /// which lands in that actor's files overlay and never in the folder.
    ///
    /// It goes through `attachment_write_as` rather than through a
    /// `DomainView`, because `domain_view` is `pub(crate)` and an integration
    /// test cannot build one. The receipt's `draft` flag is asserted here, so a
    /// fixture can never quietly write the team's folder instead.
    async fn file(&self, domain: &str, actor: &str, path: &str, bytes: &[u8]) {
        let written = self
            .engine
            .attachment_write_as(domain, path, bytes.to_vec(), &scope_of(actor))
            .await
            .unwrap();
        assert!(written.draft, "a write in review mode is a draft: {path}");
    }

    /// One actor's deletion of a reviewed file: a marker in their files
    /// overlay, with the folder untouched.
    async fn delete_file(&self, domain: &str, actor: &str, path: &str) {
        let draft = self
            .engine
            .attachment_delete_as(domain, path, &scope_of(actor))
            .await
            .unwrap();
        assert!(draft, "a deletion in review mode is a draft: {path}");
    }

    /// What one actor's files overlay holds on disk, as `(path, tombstone)`
    /// pairs ordered by path.
    fn files_held(&self, domain: &str, actor: &str) -> Vec<(String, bool)> {
        let dir = self
            .state
            .join("overlays")
            .join(domain)
            .join(actor)
            .join("files");
        let mut out = Vec::new();
        fn walk(dir: &std::path::Path, prefix: &str, out: &mut Vec<(String, bool)>) {
            let Ok(listed) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in listed.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                let rel = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                if entry.path().is_dir() {
                    walk(&entry.path(), &rel, out);
                } else if let Some(base) = rel.strip_suffix(".tombstone") {
                    out.push((base.to_string(), true));
                } else {
                    out.push((rel, false));
                }
            }
        }
        walk(&dir, "", &mut out);
        out.sort();
        out
    }

    /// What one actor holds, as `(path, content, tombstone)` triples ordered by
    /// path.
    async fn held(&self, domain: &str, actor: &str) -> Vec<(String, String, bool)> {
        let store = self.store.lock().await;
        let id = self.domain_id(&*store, domain).await;
        store
            .overlay_entries(id, actor)
            .await
            .unwrap()
            .into_iter()
            .map(|e| (e.path, e.content, e.tombstone))
            .collect()
    }

    /// Record the domain's working tree as its origin base snapshot, the way a
    /// first pull would have: every file it holds, at the bytes it holds them
    /// at. A domain whose snapshot says exactly what is on disk has nothing
    /// unshared, which is the state enabling review mode insists on.
    fn snapshot_origin(&self, domain: &str) {
        let commit = std::fs::read_to_string(self.origins.join(domain).join("state.json"))
            .ok()
            .and_then(|text| {
                serde_json::from_str::<serde_json::Value>(&text).ok()?["base_commit"]
                    .as_str()
                    .map(str::to_string)
            })
            .unwrap_or_default();
        self.snapshot_origin_at(domain, &commit);
    }

    /// The same, at an explicit base commit - what the first snapshot uses,
    /// since there is no earlier state to read the commit back out of.
    fn snapshot_origin_at(&self, domain: &str, commit: &str) {
        let root = self.domain_root(domain);
        let mut state = crystalline_remote::state::OriginState::new("acme/team", "main");
        state.base_commit = commit.to_string();
        for entry in walkdir::WalkDir::new(&root).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            let bytes = std::fs::read(entry.path()).unwrap();
            let rel = entry
                .path()
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            state.files.insert(
                rel.clone(),
                crystalline_remote::state::BaseStamp {
                    sha256: crate::support::sha256_hex(&bytes),
                    size: bytes.len() as u64,
                },
            );
            // The copies a pull records beside the stamps, which are the side
            // a share of a reviewing domain stages its tree from and the side
            // a direct commit writes the folder back out of. A snapshot with
            // stamps and no copies is the damaged state a share refuses, so
            // the fixture records both the way a pull does.
            crystalline_remote::state::write_base_file(&self.origins.join(domain), &rel, &bytes)
                .unwrap();
        }
        state.save(&self.origins.join(domain)).unwrap();
    }
}

/// **A wipe and rebuild leaves the files overlay exactly where it was, and
/// never reads one of its files back as a draft.**
///
/// The two substrates share an actor folder, and the restore walks that folder.
/// What keeps them apart is one fact - the walk keeps only `.md` and
/// `.md.tombstone`, and a validated attachment path can never end in `.md` -
/// and this is where that fact has to hold or a wipe turns a screenshot into an
/// engram row. Planted adversarially: the actor holds a draft, an overlay file
/// and a deletion marker at once.
#[tokio::test]
async fn an_index_wipe_leaves_the_files_overlay_alone() {
    let f = review_fixture().await;
    let alice = Scope::User {
        account: "alice".to_string(),
        admin: false,
    };
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.engine
        .attachment_write_as("team", "assets/deck.png", b"deck bytes".to_vec(), &alice)
        .await
        .unwrap();
    // A file the team reviewed, so alice's delete of it is a marker rather than
    // a removal - the shape the walk must also pass over.
    let assets = f.domain_root("team").join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(assets.join("gone.png"), b"gone bytes").unwrap();
    f.engine.sync(None).await.unwrap();
    f.engine
        .attachment_delete_as("team", "assets/gone.png", &alice)
        .await
        .unwrap();

    let file = f.state.join("overlays/team/alice/files/assets/deck.png");
    let marker = f
        .state
        .join("overlays/team/alice/files/assets/gone.png.tombstone");
    assert!(
        file.is_file() && marker.is_file(),
        "both shapes are planted"
    );
    let before = std::fs::read(&file).unwrap();

    {
        let store = f.store.lock().await;
        store.wipe().await.unwrap();
    }
    f.engine.sync(None).await.unwrap();

    assert_eq!(
        f.held("team", "alice").await,
        vec![("plan.md".to_string(), ALICE_DRAFT.to_string(), false)],
        "the draft came back and neither the overlay file nor its marker became a row"
    );
    assert!(
        file.is_file() && marker.is_file(),
        "and both are still on disk, untouched by the rebuild"
    );
    assert_eq!(std::fs::read(&file).unwrap(), before, "byte for byte");

    // And they are still hers to read, which is the whole reason they survived.
    let (bytes, _) = f
        .engine
        .attachment_read_as("team", "assets/deck.png", &alice)
        .await
        .unwrap();
    assert_eq!(bytes, before);
}

/// The whole point of the journal: an index destroyed and rebuilt from the
/// files on disk has nothing to rebuild a draft from, so the drafts come back
/// from the mirror instead.
///
/// The wipe is reproduced as `Store::wipe` plus a rebuilding sync, which is
/// what `crystalline reindex --wipe` does to the database - the CLI verb
/// itself needs the index file to itself and cannot run against this in-memory
/// store, so its own wiring is pinned by `crates/cli/tests/knowledge/data.rs`.
///
/// Three shapes, because they fail differently: a draft over a file that is
/// still there, a draft at a path no file holds, and one actor's tombstone of
/// a base row, which carries no content of its own and is rebuilt from the
/// base.
#[tokio::test]
async fn an_index_wipe_keeps_drafts_through_the_journal() {
    // In review mode, which is the only place the restore runs: a domain that
    // reviews nothing is passed over, so its leftover mirror is not written
    // back into the index on every sync
    // (`a_restore_passes_over_a_domain_that_reviews_nothing`).
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.tombstone("team", "bob", "plan.md").await;

    {
        let store = f.store.lock().await;
        store.wipe().await.unwrap();
    }
    assert!(
        f.held("team", "alice").await.is_empty(),
        "the wipe really took the rows"
    );

    // The rebuild: the base comes back from the files, the drafts from the
    // journal.
    f.engine.sync(None).await.unwrap();

    assert_eq!(
        f.held("team", "alice").await,
        vec![
            ("fresh.md".to_string(), ALICE_NEW.to_string(), false),
            ("plan.md".to_string(), ALICE_DRAFT.to_string(), false),
        ],
        "both of alice's drafts came back, content and all"
    );
    let bob = f.held("team", "bob").await;
    assert_eq!(bob.len(), 1, "bob holds his one deletion: {bob:?}");
    assert_eq!(bob[0].0, "plan.md");
    assert!(bob[0].2, "and it is still a tombstone");
    // A tombstone's mirror carries no content of its own, so the row comes back
    // from the base row it deletes - the base's own content, not a guess.
    let base_content = {
        let store = f.store.lock().await;
        let id = f.domain_id(&*store, "team").await;
        store.engram_content(id, "plan.md").await.unwrap().unwrap()
    };
    assert_eq!(
        bob[0].1, base_content,
        "the restored tombstone stands over the base row's own content"
    );

    // A restored draft is a whole row, chunks included. Task 1 kept
    // `chunks_needing_embedding` unscoped precisely so a draft's chunks reach
    // the same embedding backlog a base row's do; a restore that wrote the row
    // and no chunks would make every draft that has been through a wipe
    // permanently un-embeddable, and nothing else in the wave would notice.
    let backlog = {
        let store = f.store.lock().await;
        store
            .chunks_needing_embedding("test-model", None, 100, None)
            .await
            .unwrap()
    };
    assert!(
        backlog
            .iter()
            .any(|job| job.text.contains("a page only alice has")),
        "the restored draft is in the embedding backlog like any other row: {:?}",
        backlog.iter().map(|j| &j.text).collect::<Vec<_>>()
    );
    // And its edges resolve. The draft relates to the base engram, and asking
    // the store to resolve what is still pending is the only probe that can see
    // a draft's edges at all today: every reading surface is screened to the
    // base until Task 5 threads the actor through them. A restore that left the
    // rows pending would have work for this call to do.
    let pending = {
        let store = f.store.lock().await;
        let id = f.domain_id(&*store, "team").await;
        (
            store.resolve_pending_relations(id).await.unwrap(),
            store.resolve_pending_links(id).await.unwrap(),
        )
    };
    assert_eq!(
        pending,
        (0, 0),
        "the restore left no relation or link of its own pointing forward"
    );

    // The base is untouched by any of it: a reader who is nobody in particular
    // still sees what the files say.
    let base = f
        .engine
        .read_engram(
            &ReadParams {
                identifier: "plan".to_string(),
                domain: Some("team".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        base["content"]
            .as_str()
            .unwrap_or_default()
            .contains("as the team has it"),
        "the base row is what the files say: {base}"
    );

    // Store rows win. An actor's live row is the truth and the journal is the
    // mirror, so a later sync fills gaps and overwrites nothing.
    {
        let store = f.store.lock().await;
        let id = f.domain_id(&*store, "team").await;
        let moved_on = ALICE_DRAFT.replace("alice would have it", "alice has since moved on to");
        store
            .upsert_overlay(id, "alice", &record(&moved_on, "plan.md"))
            .await
            .unwrap();
    }
    f.engine.sync(None).await.unwrap();
    let alice = f.held("team", "alice").await;
    assert!(
        alice[1].1.contains("since moved on"),
        "the row the store holds is never overwritten by the mirror: {alice:?}"
    );
}

/// A domain's removal takes every actor's drafts with it - the rows and the
/// mirror that would bring them back, together - and the preview says how many
/// are at stake before anybody answers the question.
#[tokio::test]
async fn removing_a_domain_sweeps_every_actors_journal_and_names_the_counts() {
    let f = fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.tombstone("team", "bob", "plan.md").await;

    let preview = f
        .engine
        .domain_remove_preview(
            "team",
            &Scope::Unrestricted,
            false,
            &named(&["alice", "bob"]),
        )
        .await
        .unwrap();
    assert_eq!(
        preview["drafts"],
        serde_json::json!([
            { "actor": "alice", "entries": 2 },
            { "actor": "bob", "entries": 1 },
        ]),
        "the preview names every actor's count before the question is put: {preview}"
    );
    assert_eq!(preview["drafts_unknown"], serde_json::json!(false));

    let report = f
        .engine
        .unregister_domain(
            "team",
            &Scope::Unrestricted,
            false,
            &named(&["alice", "bob"]),
        )
        .await
        .unwrap();
    assert_eq!(
        report["drafts_swept"],
        serde_json::json!(3),
        "the receipt says how many mirrored drafts went with it: {report}"
    );
    assert!(
        overlay_journal::journal_entries(&f.state, "team")
            .entries
            .is_empty(),
        "no actor's mirror is left behind"
    );
    assert!(
        !f.state.join("overlays/team").exists(),
        "and the domain's journal folder is gone"
    );
}

/// The reviewed team domain with an accounts store behind it, so a scope can be
/// somebody in particular: `keeper` holds the domain, `mem` is an editor in it,
/// and the domain is private, which is what makes membership decide anything.
///
/// The holder is `keeper` rather than `owner` because `owner` is the actor key
/// the machine owner's own drafts carry, and no account may hold it - which is
/// what lets a test below have both at once: drafts filed under `owner` and a
/// person who holds the domain asking about them.
async fn screened_origin_fixture() -> Fixture {
    let f = reviewed_origin_fixture().await;
    let auth = Arc::new(
        crystalline_service::rest::AuthStore::open(&f.root.join("web-auth.db"))
            .await
            .unwrap(),
    );
    for name in ["keeper", "mem"] {
        auth.add_user(
            name,
            name,
            None,
            crystalline_service::rest::Role::Editor,
            "pw1234567890",
        )
        .await
        .unwrap();
    }
    auth.set_domain_visibility("team", true, "keeper")
        .await
        .unwrap();
    auth.upsert_domain_member(
        "team",
        "mem",
        crystalline_service::rest::MemberLevel::Editor,
        None,
        "keeper",
    )
    .await
    .unwrap();
    f.engine
        .set_domain_access(Arc::new(crystalline_service::DomainAccess::new(auth)));
    f
}

/// A status tells everybody what they are holding and tells the domain's owner
/// who else is holding anything.
///
/// The two halves are one rule: a count of your own unshared work is yours to
/// know, and a count of somebody else's is the coordination view of whoever
/// holds the domain. A member gets the first and not the second - not a
/// refusal, just no key - because a member asking after their own drafts is
/// not asking about anybody else's.
#[tokio::test]
async fn a_members_status_carries_only_its_own_count() {
    let f = screened_origin_fixture().await;
    f.draft("team", "mem", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "keeper", "fresh.md", ALICE_NEW).await;
    f.tombstone("team", "keeper", "plan.md").await;

    let mine = f
        .engine
        .origin_status(Some("team"), false, false, &account("mem"))
        .await
        .unwrap();
    let entry = &mine["domains"][0];
    assert_eq!(
        entry["my_drafts"],
        serde_json::json!(1),
        "a member is told what a member is holding: {entry}"
    );
    assert!(
        entry.get("drafts").is_none(),
        "and nothing about anybody else: {entry}"
    );

    let theirs = f
        .engine
        .origin_status(Some("team"), false, false, &account("keeper"))
        .await
        .unwrap();
    let entry = &theirs["domains"][0];
    assert_eq!(
        entry["my_drafts"],
        serde_json::json!(2),
        "a deletion is unshared work like any other draft, so it counts: {entry}"
    );
    assert_eq!(
        entry["drafts"],
        serde_json::json!([
            { "actor": "keeper", "entries": 2 },
            { "actor": "mem", "entries": 1 },
        ]),
        "whoever holds the domain sees who is drafting here and how much: {entry}"
    );
    let text = entry.to_string();
    for secret in ["plan.md", "fresh.md", "alice would have it"] {
        assert!(
            !text.contains(secret),
            "counts are not content, and {secret} is in the report: {text}"
        );
    }
}

/// A domain that takes changes directly carries neither key.
///
/// `my_drafts: 0` on a domain nobody can draft in would say "you are holding
/// nothing here", which reads as "you could be". The key's presence is what
/// says the domain reviews at all, exactly as `out_of_band`'s is.
#[tokio::test]
async fn a_direct_domains_status_says_nothing_about_drafts() {
    let f = origin_fixture().await;
    let status = f
        .engine
        .origin_status(Some("team"), false, false, &Scope::Unrestricted)
        .await
        .unwrap();
    let entry = &status["domains"][0];
    assert!(
        entry.get("my_drafts").is_none() && entry.get("drafts").is_none(),
        "a domain that takes changes directly has no drafts to report: {entry}"
    );
}

/// Actor names as a removal takes them, so a test reads as the call it makes.
fn named(actors: &[&str]) -> Vec<String> {
    actors.iter().map(|a| (*a).to_string()).collect()
}

/// The question a removal puts is answered from the rows, not from their
/// mirror.
///
/// A draft row can land while its journal entry fails - `write_overlay_entry`
/// reports that as a `draft_warning` and keeps the row - and the row is the
/// draft. A preview counting the mirror would tell somebody that nobody is
/// holding work in a domain where somebody is, in front of the one call that
/// ends it for good.
#[tokio::test]
async fn the_removal_preview_counts_the_rows_not_the_mirror() {
    let f = fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    // Bob's row, with no mirror beside it: the draft whose journal write did
    // not land.
    {
        let store = f.store.lock().await;
        let id = f.domain_id(&*store, "team").await;
        store
            .upsert_overlay(id, "bob", &record(ALICE_NEW, "fresh.md"))
            .await
            .unwrap();
    }
    assert_eq!(
        overlay_journal::journal_counts(&f.state, "team")
            .per_actor
            .into_iter()
            .collect::<Vec<_>>(),
        vec![("alice".to_string(), 1)],
        "the mirror knows about alice alone, which is the whole point"
    );

    let preview = f
        .engine
        .domain_remove_preview(
            "team",
            &Scope::Unrestricted,
            false,
            &named(&["alice", "bob"]),
        )
        .await
        .unwrap();
    assert_eq!(
        preview["drafts"],
        serde_json::json!([
            { "actor": "alice", "entries": 1 },
            { "actor": "bob", "entries": 1 },
        ]),
        "the rows are the authority, mirror or no mirror: {preview}"
    );
    assert_eq!(preview["drafts_unknown"], serde_json::json!(false));
}

/// Ending a domain ends everybody's unshared work in it, so somebody else's is
/// never ended by omission.
///
/// The same rule leaving review mode applies, with the one difference that
/// makes it simpler: a removal has no fold to offer, so the answer is not what
/// happens to each actor's drafts but that each actor's drafts are being
/// ended. Naming them is the answer. The caller's OWN drafts need no naming -
/// they are the one person in the room who already knows.
#[tokio::test]
async fn removing_a_domain_refuses_until_every_other_actors_drafts_are_named() {
    let f = fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.tombstone("team", "bob", "plan.md").await;

    let err = f
        .engine
        .unregister_domain("team", &Scope::Unrestricted, false, &[])
        .await
        .expect_err("somebody else's drafts are not ended by omission");
    let text = err.to_string();
    for expected in ["alice", "2 drafts", "bob", "1 draft", "end_drafts"] {
        assert!(
            text.contains(expected),
            "the refusal names who and how many, and how to answer: {text}"
        );
    }
    // Names and counts, never the work itself: a refusal is read by somebody
    // who may end these drafts and may not read them.
    for secret in [
        "plan.md",
        "fresh.md",
        "alice would have it",
        "only alice has",
    ] {
        assert!(
            !text.contains(secret),
            "a count is not a disclosure, and {secret} is in the refusal: {text}"
        );
    }
    assert!(
        !overlay_journal::journal_entries(&f.state, "team")
            .entries
            .is_empty(),
        "and nothing was swept on the way to refusing"
    );
    assert_eq!(f.held("team", "alice").await.len(), 2, "with its drafts");

    // An actor who holds nothing here is somebody meaning a different domain
    // or a different moment, exactly as it is on the way out of review mode.
    let err = f
        .engine
        .unregister_domain(
            "team",
            &Scope::Unrestricted,
            false,
            &named(&["alice", "bob", "carol"]),
        )
        .await
        .expect_err("naming a stranger is not an answer about this domain");
    assert!(
        err.to_string().contains("carol"),
        "and the refusal says who nobody is: {err}"
    );

    // Named, and it goes.
    let report = f
        .engine
        .unregister_domain(
            "team",
            &Scope::Unrestricted,
            false,
            &named(&["alice", "bob"]),
        )
        .await
        .unwrap();
    assert_eq!(report["drafts_swept"], serde_json::json!(3));
}

/// Nobody is asked to confirm the ending of their own drafts.
///
/// A local session is the machine owner and drafts as `owner`. A removal that
/// made them name themselves would be a question with one possible answer,
/// asked of the person who just asked for the removal.
#[tokio::test]
async fn a_removal_asks_nothing_about_the_callers_own_drafts() {
    let f = fixture().await;
    f.draft("team", "owner", "plan.md", ALICE_DRAFT).await;

    let preview = f
        .engine
        .domain_remove_preview("team", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(
        preview["drafts"],
        serde_json::json!([{ "actor": "owner", "entries": 1 }]),
        "the preview still says what would be lost: {preview}"
    );
    let report = f
        .engine
        .unregister_domain("team", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(report["drafts_swept"], serde_json::json!(1));
}

/// Naming yourself is an answer a removal takes, and never one it asks for.
///
/// The preview lists every actor holding drafts, the caller among them, and the
/// MCP confirmation question reads that list out. A client that answers with the
/// list it was shown has to be served, or the refusal would instruct the very
/// thing it refuses - and the verb this one mirrors, leaving review mode, wants
/// the caller named. So both answers are good: with your own name in the list,
/// and without it.
#[tokio::test]
async fn a_removal_accepts_the_callers_own_name_and_never_asks_for_it() {
    let f = fixture().await;
    f.draft("team", "owner", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;

    // The list the preview shows, answered back verbatim.
    let preview = f
        .engine
        .domain_remove_preview(
            "team",
            &Scope::Unrestricted,
            false,
            &named(&["alice", "owner"]),
        )
        .await
        .expect("the answer a client reads off the preview is an answer");
    assert_eq!(
        preview["drafts"],
        serde_json::json!([
            { "actor": "alice", "entries": 1 },
            { "actor": "owner", "entries": 1 },
        ]),
        "and the preview does list the caller, which is why: {preview}"
    );

    // And the shorter answer, which is the one the refusal asks for.
    f.engine
        .domain_remove_preview("team", &Scope::Unrestricted, false, &named(&["alice"]))
        .await
        .expect("your own drafts need no naming");

    let report = f
        .engine
        .unregister_domain(
            "team",
            &Scope::Unrestricted,
            false,
            &named(&["owner", "alice"]),
        )
        .await
        .unwrap();
    assert_eq!(report["drafts_swept"], serde_json::json!(2));
}

/// A removal that is going to refuse closes nobody's co-editing room.
///
/// The rows and the journal surviving say nothing about this: the sweep runs
/// before either of them is touched, so a gate decided after it would refuse
/// with somebody's unsaved room already closed. The claim is written into
/// `unregister_domain`'s ordering comment, and this is what holds it there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_removal_closes_no_co_editing_room() {
    let f = fixture().await;
    let sessions = crystalline_service::collab::session::CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    let _joined = sessions.join("team", "plan", None).await.unwrap();
    assert_eq!(sessions.session_count().await, 1, "the room is open");

    f.engine
        .unregister_domain("team", &Scope::Unrestricted, false, &[])
        .await
        .expect_err("alice's drafts are not ended by omission");
    assert_eq!(
        sessions.session_count().await,
        1,
        "and the room somebody is typing in is still open"
    );
}

/// An archive import writes the folder the team shares, so a domain that
/// reviews changes refuses one - and the preview, which writes nothing, goes on
/// answering.
///
/// It is the same rule the cross-domain move is refused by: the folder changes
/// only by a pull, and an import is a write of the folder under an admin's
/// hand. A domain in review mode has no answer for "import this as whose
/// draft", because an import is not anybody's draft.
#[tokio::test]
async fn an_archive_import_into_a_reviewing_domain_is_refused_with_the_folder_rule() {
    let f = review_fixture().await;
    let files = vec![(
        "fresh.md".to_string(),
        ALICE_NEW.replace("permalink: fresh", "permalink: imported"),
    )];

    // The preview still answers: it writes nothing, and a question about a
    // refusal is not the refusal.
    let preview = f
        .engine
        .import_domain_files("team", &files, false, true)
        .await
        .unwrap();
    assert_eq!(preview["dry_run"], serde_json::json!(true), "{preview}");

    let refused = f
        .engine
        .import_domain_files("team", &files, false, false)
        .await
        .expect_err("an import writes the folder, and this domain's folder changes by a pull");
    let text = refused.to_string();
    assert!(
        matches!(
            &refused,
            crystalline_service::engine::EngineError::Refused(_)
        ),
        "it is a refusal, not an invalid request: {refused:?}"
    );
    assert!(
        text.contains("team") && text.contains("reviews changes"),
        "the refusal names the domain and why: {text}"
    );
    assert!(
        text.contains("Write it there"),
        "and says what to do instead: {text}"
    );
    assert!(
        !f.domain_root("team").join("fresh.md").exists(),
        "and nothing landed in the folder"
    );
}

/// A PNG stand-in: it never has to decode, only to travel unchanged, so it is
/// a short blob carrying the NUL a text-shaped path would lose.
const DECK_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00a deck somebody drafted";
/// A file the team already has, so a draft can delete one.
const OLD_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00the team's old deck";

/// Every attachment path the domain's own rows hold, ordered.
async fn attachment_paths(f: &Fixture) -> Vec<String> {
    let mut out: Vec<String> = f
        .engine
        .attachment_list("team")
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.path)
        .collect();
    out.sort();
    out
}

/// A file somebody drafted is unshared work exactly as a drafted page is, so
/// the removal counts it and asks about it by name - and a files overlay that
/// cannot be read is not an empty one.
///
/// The files overlay is primary data rather than a mirror of a row, which is
/// what makes this different from the journal beside it: a journal nobody can
/// read is a copy of rows that are readable, while a files overlay nobody can
/// read is work nobody can account for. So it refuses, exactly as an index that
/// cannot be asked does, and for the same reason - the branch that decides
/// whether somebody's only copy of their work is deleted must never read a
/// failure as "there was nothing there".
#[tokio::test]
async fn the_removal_gate_counts_files_as_drafts_and_an_unreadable_files_folder_refuses() {
    let f = review_fixture().await;
    f.file("team", "bob", "assets/deck.png", DECK_PNG).await;

    // Named, because the preview raises every refusal the removal would: an
    // unnamed actor holding anything is exactly the refusal asserted below.
    let preview = f
        .engine
        .domain_remove_preview("team", &Scope::Unrestricted, false, &["bob".to_string()])
        .await
        .unwrap();
    assert_eq!(
        preview["drafts"],
        serde_json::json!([{ "actor": "bob", "entries": 1 }]),
        "his one file is one draft: {preview}"
    );
    assert_eq!(preview["drafts_unknown"], serde_json::json!(false));

    let refused = f
        .engine
        .unregister_domain("team", &Scope::Unrestricted, false, &[])
        .await
        .expect_err("a file somebody drafted is not ended by omission");
    assert!(
        refused.to_string().contains("bob (1 draft)"),
        "the refusal names him and what he is holding: {refused}"
    );

    // The folder is not a folder any more. Portable, deterministic, and
    // exactly as unreadable as a permission problem.
    let files = f.state.join("overlays/team/bob/files");
    std::fs::remove_dir_all(&files).unwrap();
    std::fs::write(&files, "not a folder").unwrap();

    // The preview raises the removal's own refusals before it shapes an
    // answer, so an unreadable count is a refusal here rather than a
    // `drafts_unknown: true` body: the question is never put about a removal
    // that would refuse anyway.
    let refused = f
        .engine
        .domain_remove_preview("team", &Scope::Unrestricted, false, &["bob".to_string()])
        .await
        .expect_err("a count nothing could read is asked about by nobody");
    assert!(
        refused.to_string().contains("could not be read"),
        "and the preview says why: {refused}"
    );
    let refused = f
        .engine
        .unregister_domain("team", &Scope::Unrestricted, false, &["bob".to_string()])
        .await
        .expect_err("a count nothing could read refuses however it was answered");
    assert!(
        refused.to_string().contains("could not be read"),
        "and it says why: {refused}"
    );

    // Readable again, and the removal that follows says how much it took: the
    // journal's sweep carries the files away with the drafts by construction,
    // so a count that left them out would be a number smaller than the loss.
    std::fs::remove_file(&files).unwrap();
    f.file("team", "bob", "assets/deck.png", DECK_PNG).await;
    let report = f
        .engine
        .unregister_domain("team", &Scope::Unrestricted, false, &["bob".to_string()])
        .await
        .unwrap();
    assert_eq!(
        report["drafts_swept"],
        serde_json::json!(1),
        "the one file went with the domain, and is counted: {report}"
    );
}

/// Every count of drafts is one count: the listing's own `my_drafts`, the
/// domain's sync status and the owner-only `drafts` view all answer rows plus
/// files, because all three are derived in one place.
#[tokio::test]
async fn my_drafts_and_the_drafts_route_count_files_beside_rows() {
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.file("team", "alice", "assets/deck.png", DECK_PNG).await;
    f.file("team", "alice", "assets/notes.png", DECK_PNG).await;

    let listing = f
        .engine
        .list_domains(
            &crystalline_service::params::ListDomainsParams::default(),
            &account("alice"),
        )
        .await
        .unwrap();
    let team = listing["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "team")
        .cloned()
        .unwrap();
    assert_eq!(
        team["my_drafts"],
        serde_json::json!(3),
        "her page and her two files: {team}"
    );

    let drafts = f
        .engine
        .domain_drafts("team", &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(
        drafts,
        serde_json::json!({ "actors": [{ "actor": "alice", "entries": 3 }] }),
        "and whoever owns the domain sees the same three: {drafts}"
    );
}

/// A member is told what a member is holding, on the one read every member
/// already makes.
///
/// The domain's sync status carries the same count, and a plain member cannot
/// reach that route: it is gated with the share verbs. So the listing carries
/// it too - a count of your own unshared work is a fact about you, and the
/// screen that says "you have work waiting here" must not need permission to
/// share in order to say it.
#[tokio::test]
async fn a_members_listing_carries_its_own_draft_count() {
    let f = screened_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.tombstone("team", "alice", "gone.md").await;
    f.draft("team", "owner", "fresh.md", ALICE_NEW).await;

    let listing = f
        .engine
        .list_domains(
            &crystalline_service::params::ListDomainsParams::default(),
            &account("alice"),
        )
        .await
        .unwrap();
    let team = listing["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "team")
        .cloned()
        .unwrap();
    assert_eq!(
        team["my_drafts"],
        serde_json::json!(2),
        "her own two, a deletion among them, and nothing of the owner's: {team}"
    );
    assert_eq!(team["review"], serde_json::json!("overlay"));
    let text = team.to_string();
    for secret in ["plan.md", "gone.md", "fresh.md", "owner"] {
        assert!(
            !text.contains(secret),
            "a listing row says how much, never whose or what, and {secret} is in it: {text}"
        );
    }
}

/// An engine that was never told where its state directory is reaches no
/// journal at all in a test build, and says which method to call.
///
/// The sweep on the removal path is `std::fs::remove_dir_all` under
/// `<state_dir>/overlays/<domain>`, so an engine falling back to the real state
/// directory is a test suite deleting a developer's own drafts by domain name -
/// silently, since the sweep is best effort, and unrecoverably, since the
/// journal is the one copy of a draft a rebuild cannot make again. An audit of
/// the fixtures is not enough (the first one missed three binaries), so the
/// resolver itself refuses under the test seam and every fixture that touches a
/// journal has to say where.
#[tokio::test]
async fn an_engine_with_no_state_dir_reaches_no_journal_in_a_test_build() {
    let f = fixture_with_state_dir(false).await;

    let err = f
        .engine
        .restore_overlays("team")
        .await
        .expect_err("a restore with nowhere to restore from is refused");
    let text = err.to_string();
    assert!(
        text.contains("with_state_dir"),
        "and the refusal names the method that fixes it: {text}"
    );

    // The removal paths do not fail - they are best effort by design - and they
    // sweep nothing. The count is another matter since Task 8: it is read from
    // the index rows rather than from the journal, so a journal nothing can
    // reach is not a count nothing can read, and the preview answers honestly
    // that nobody is drafting here.
    let preview = f
        .engine
        .domain_remove_preview("team", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(preview["drafts"], serde_json::json!([]));
    assert_eq!(
        preview["drafts_unknown"],
        serde_json::json!(false),
        "the rows answered, whatever the journal could not do: {preview}"
    );
    let report = f
        .engine
        .unregister_domain("team", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(report["drafts_swept"], serde_json::json!(0));
}

/// An empty answer and an unanswerable one are not the same thing, and a
/// destructive confirmation is the last place to confuse them.
///
/// A journal folder that cannot be enumerated used to come back as an empty
/// list, which the preview reported as an affirmative "nobody is drafting
/// here" - in front of a removal that then deletes whatever was really in
/// there. The same blindness reached the orphan sweep, where "no drafts"
/// decides whether a domain has anything to collect at all.
#[tokio::test]
async fn an_unreadable_journal_is_never_read_as_nobody_drafting() {
    let f = fixture().await;
    // The journal folder is not a folder. Portable, deterministic, and exactly
    // as unreadable as a permission problem.
    std::fs::create_dir_all(f.state.join("overlays")).unwrap();
    std::fs::write(f.state.join("overlays/team"), "not a folder").unwrap();

    // The preview counts the rows, so an unreadable journal is not an
    // unreadable count: nobody is drafting in `team`, and that is what it says.
    // `drafts_unknown` still exists for the case that IS unknown - an index
    // that could not be asked - which is the only thing left that can set it.
    let preview = f
        .engine
        .domain_remove_preview("team", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(preview["drafts"], serde_json::json!([]));
    assert_eq!(
        preview["drafts_unknown"],
        serde_json::json!(false),
        "the rows are readable, so the count is: {preview}"
    );

    // The orphan sweep, same rule. `solo` holds one actor's draft and no base
    // row, so what the journal says is the whole of what it has to collect -
    // and with the journal unreadable it keeps the domain rather than deleting
    // rows it cannot account for.
    f.draft("solo", "alice", "fresh.md", ALICE_NEW).await;
    std::fs::remove_dir_all(f.state.join("overlays/solo")).unwrap();
    std::fs::write(f.state.join("overlays/solo"), "not a folder either").unwrap();

    let report = f
        .engine
        .collect_orphaned_domains(None, false)
        .await
        .unwrap();
    assert_eq!(
        report["collected"],
        serde_json::json!([]),
        "nothing is collected while the journal cannot be read: {report}"
    );
    let solo = report["considered"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["domain"] == "solo")
        .cloned()
        .unwrap();
    assert_eq!(solo["kept"], serde_json::json!("no_rows"));
    assert_eq!(solo["drafts_unknown"], serde_json::json!(true));
    assert!(
        solo["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("could not be read"),
        "and the report says why it was kept: {solo}"
    );
    assert_eq!(
        f.held("solo", "alice").await.len(),
        1,
        "the draft row is still there, uncollected"
    );
}

/// The second removal path. The daemon's own sweep never goes through
/// `unregister_domain`: it calls `clear_domain` on a domain nobody registers.
/// A journal left behind there is worse than a leak - the next sync would
/// restore the drafts, and the rows would come back for a domain that does not
/// exist.
///
/// The orphan holds drafts and nothing else, which is the case the collector
/// cannot see on its own: `domain_stats` counts base rows, so a drafts-only
/// domain reads as empty to it and would be kept as having nothing to collect.
/// The registered domain beside it is the control: its drafts and its mirror
/// are none of this sweep's business.
#[tokio::test]
async fn an_orphan_collection_sweeps_the_journal_and_nothing_is_resurrected() {
    let f = fixture().await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    // A domain nobody registers, holding one actor's draft and no base row at
    // all - an index carried in from elsewhere, or a registration dropped by
    // hand.
    f.draft("solo", "alice", "fresh.md", ALICE_NEW).await;

    // A person asking, so the grace period is not in the way.
    let report = f
        .engine
        .collect_orphaned_domains(None, false)
        .await
        .unwrap();
    assert_eq!(
        report["collected"],
        serde_json::json!(["solo"]),
        "a domain holding only drafts is still a domain with something to collect: {report}"
    );
    assert_eq!(
        report["drafts_swept"],
        serde_json::json!(1),
        "the sweep says what it took: {report}"
    );
    assert!(
        f.held("solo", "alice").await.is_empty(),
        "the rows went with the domain"
    );
    assert!(
        overlay_journal::journal_entries(&f.state, "solo")
            .entries
            .is_empty(),
        "and so did the mirror"
    );
    assert_eq!(
        f.held("team", "alice").await.len(),
        1,
        "the registered domain's drafts are none of the sweep's business"
    );

    // And nothing brings them back: a restore into a domain nobody registers
    // is refused, so even a sync that reached this name would write no row.
    assert!(
        f.engine.restore_overlays("solo").await.is_err(),
        "restoring into an unregistered domain is refused"
    );
    f.engine.sync(None).await.unwrap();
    assert!(
        f.held("solo", "alice").await.is_empty(),
        "nothing was resurrected"
    );
}

// --- Task 4: review mode routes every write into its actor's draft ----------

/// One account, as an authenticated surface resolves it.
fn account(name: &str) -> Scope {
    Scope::User {
        account: name.to_string(),
        admin: false,
    }
}

/// The scope one actor name means. The machine owner drafts as `owner`, which
/// is [`Scope::Unrestricted`]'s own overlay key, and anybody else drafts under
/// their account.
fn scope_of(actor: &str) -> Scope {
    if actor == "owner" {
        Scope::Unrestricted
    } else {
        account(actor)
    }
}

fn write_params(domain: &str, title: &str, content: &str) -> WriteParams {
    WriteParams {
        path: None,
        base64: None,
        domain: domain.to_string(),
        title: title.to_string(),
        content: Some(content.to_string()),
        folder: None,
        engram_type: None,
        tags: vec!["team".to_string()],
        status: None,
        metadata: None,
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

fn read(identifier: &str) -> ReadParams {
    ReadParams {
        identifier: identifier.to_string(),
        domain: Some("team".to_string()),
        share_link: None,
        include_images: None,
    }
}

impl Fixture {
    /// The markdown one actor sees at an identifier, or the error text when
    /// that actor sees nothing there.
    async fn reads(&self, identifier: &str, scope: &Scope) -> std::result::Result<String, String> {
        match self.engine.read_engram(&read(identifier), scope).await {
            Ok(value) => Ok(value["content"].as_str().unwrap_or_default().to_string()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Every file under the domain's folder, as (relative path, bytes), so a
    /// test can say "the tree did not move" about the whole tree rather than
    /// about the one file it remembered to check.
    fn tree(&self, domain: &str) -> Vec<(String, String)> {
        let root = self.domain_root(domain);
        let mut out = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let rel = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push((rel, std::fs::read_to_string(&path).unwrap_or_default()));
                }
            }
        }
        out.sort();
        out
    }
}

/// The headline property of review mode, in one test: a write by an
/// authenticated account changes nothing on disk, lands as that account's own
/// A domain that stopped reviewing reads one way, on every verb.
///
/// The rows do not go when the mode does: a fold that failed halfway, a
/// hand-edited config, an environment variable somebody unset all leave a
/// domain that reviews nothing holding somebody's drafts. `read_engram` has
/// always answered the folder there - its view asks the domain whether it
/// reviews changes - while search, the advisory and the graph asked only who
/// was calling. So a person's own search went on answering with a draft of
/// theirs that nothing would ever fold, while a read of the same engram
/// answered the file they had just written, and no receipt said why.
///
/// Here the domain takes changes directly and a draft row stands over
/// `plan.md` anyway, which is exactly the leftover state. Every verb answers
/// the folder.
#[tokio::test]
async fn a_domain_that_stopped_reviewing_serves_no_stale_draft() {
    let f = fixture().await;
    let alice = account("alice");
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;

    let page = f.engine.read_engram(&read("plan"), &alice).await.unwrap();
    assert!(
        page["content"]
            .as_str()
            .unwrap()
            .contains("as the team has it"),
        "a read answers the folder here, as it always has: {page}"
    );

    let search = async |query: &str| {
        f.engine
            .search_engrams(
                &crystalline_service::params::SearchParams {
                    query: Some(query.to_string()),
                    domains: vec!["team".to_string()],
                    ..Default::default()
                },
                &alice,
            )
            .await
            .unwrap()
    };
    assert_eq!(
        search("alice would have it").await["total"],
        serde_json::json!(0),
        "and a search does not hand her a draft the domain has stopped keeping"
    );
    assert_eq!(
        search("as the team has it").await["total"],
        serde_json::json!(1),
        "while the row the folder describes is where it always was"
    );

    assert_eq!(
        slice_nodes(&f.context("crystalline://team/plan", &alice).await.unwrap()),
        vec!["plan".to_string()],
        "and the graph draws the base row, unmarked"
    );
}

/// A restore passes over a domain that reviews nothing.
///
/// The journal is the one copy of a draft a rebuild can bring back, and the
/// sync pass reads it for every domain on every pass. A domain that has
/// stopped reviewing must not have drafts mirrored back INTO its index, or the
/// leftover state above is recreated on every sync rather than merely left
/// behind once. The bytes stay on disk: putting the domain back into review
/// mode is what brings them back, which is the only reading of them anybody
/// can act on.
#[tokio::test]
async fn a_restore_passes_over_a_domain_that_reviews_nothing() {
    let direct = fixture().await;
    overlay_journal::journal_write(&direct.state, "team", "alice", "plan.md", ALICE_DRAFT).unwrap();
    assert_eq!(
        direct.engine.restore_overlays("team").await.unwrap(),
        0,
        "nothing is mirrored back into a domain that reviews nothing"
    );
    assert!(direct.held("team", "alice").await.is_empty());
    assert_eq!(
        overlay_journal::journal_entries(&direct.state, "team")
            .entries
            .len(),
        1,
        "and the draft is still on disk, for the domain that reviews again"
    );

    let reviewing = review_fixture().await;
    overlay_journal::journal_write(&reviewing.state, "team", "alice", "plan.md", ALICE_DRAFT)
        .unwrap();
    assert_eq!(
        reviewing.engine.restore_overlays("team").await.unwrap(),
        1,
        "and a reviewing domain restores it, which is the guard passing rather \
         than refusing everything"
    );
}

/// The way out of the leftover state: fold or discard, on a domain whose
/// config says nothing about reviewing any more.
///
/// This is the recovery the state above needs, and it has to work on the
/// config as it stands rather than on the config the drafts were written
/// under - an operator who unset `CRYSTALLINE_DOMAIN_TEAM_REVIEW` and
/// restarted, or who edited the key out by hand, has no way to put the domain
/// back the way it was before asking for the drafts to be folded.
#[tokio::test]
async fn a_domain_that_reviews_nothing_can_still_fold_the_drafts_it_holds() {
    let f = fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(receipt["applied"], serde_json::json!(true));
    assert!(
        std::fs::read_to_string(f.root.join("team").join("plan.md"))
            .unwrap()
            .contains("as alice would have it"),
        "her draft is in the folder now"
    );
    assert!(
        f.held("team", "alice").await.is_empty(),
        "and it is nobody's draft any more"
    );
}

/// A draft of the MANIFEST that switches Reflection on was screened when it
/// was written; folding it is the moment the switch lands, so the fold
/// seeds the pact the way the policy edit does when it writes the switch.
#[tokio::test]
async fn folding_a_draft_that_switches_reflection_on_seeds_the_pact() {
    let f = review_fixture().await;
    // This fixture's domain has no origin, so a MANIFEST that kept the team
    // marker would be a stray clone whose Reflection is refused; the draft
    // drops it to stay the local domain the scenario is about.
    let on = MANIFEST
        .replace("team: github\n", "")
        .replace("status: stable\n", "status: stable\nreflection: on\n");
    f.draft("team", "alice", "MANIFEST.md", &on).await;
    let mut rx = f.engine.changes().subscribe();
    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    // The fold is where the switch lands, so it is announced there, once.
    let mut switched = Vec::new();
    while let Ok(envelope) = rx.try_recv() {
        if let crystalline_service::changes::Change::Reflection(change) = envelope.change {
            switched.push((change.domain, change.path, change.kind));
        }
    }
    assert_eq!(
        switched,
        vec![(
            "team".to_string(),
            String::new(),
            crystalline_service::changes::ReflectionChangeKind::Switched
        )]
    );
    let root = f.root.join("team");
    assert_eq!(
        std::fs::read_to_string(root.join("MANIFEST.md")).unwrap(),
        on
    );
    assert!(
        root.join("reflections/PACT.md").is_file(),
        "the pact is seeded"
    );
    assert_eq!(
        f.engine.reflection_state("team").await.unwrap(),
        crystalline_service::ReflectionState::On {
            home: crystalline_service::ReflectionHome::Local
        }
    );
}

/// A fold whose MANIFEST draft switches the Reflection off saves and closes
/// the domain's reflection rooms first, and tells their sockets why:
/// `switched_off`, not the `internal` the sweep after it would say.
#[tokio::test]
async fn folding_a_draft_that_switches_reflection_off_closes_its_rooms_as_switched_off() {
    let on = MANIFEST.replace("status: stable\n", "status: stable\nreflection: on\n");
    let f = build_fixture(&on, true, true, None, false, false).await;
    let root = f.root.join("team");
    std::fs::create_dir_all(root.join("reflections/guides")).unwrap();
    std::fs::write(
        root.join("reflections/guides/a.md"),
        "# A\n\n## One\n<!-- r:aaaa1111 -->\n\nFirst.\n",
    )
    .unwrap();
    let sessions = CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    let mut joined = sessions
        .join_reflection("team", "guides/a.md", "ada")
        .await
        .unwrap();
    f.draft("team", "alice", "MANIFEST.md", MANIFEST).await;
    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("MANIFEST.md")).unwrap(),
        MANIFEST,
        "the switch-off was folded"
    );
    let reason = loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(10), joined.rx.recv())
            .await
            .expect("a control frame arrives in time")
            .expect("the broadcast channel stays open");
        let mut decoder = DecoderV1::from(frame.bytes.as_ref());
        let closed = MessageReader::new(&mut decoder)
            .flatten()
            .find_map(|message| match message {
                Message::Custom(tag, payload)
                    if tag == crystalline_service::collab::control::CONTROL_TAG =>
                {
                    match crystalline_service::collab::control::decode(&payload) {
                        Some(crystalline_service::collab::control::Control::Closed {
                            reason,
                            ..
                        }) => Some(reason),
                        _ => None,
                    }
                }
                _ => None,
            });
        if let Some(reason) = closed {
            break reason;
        }
    };
    assert_eq!(reason, "switched_off");
}

/// The fold seeds the pact before the switch lands, as the policy edit
/// does: a pact that cannot be written refuses the fold, the domain goes on
/// reviewing with the draft still held, and the same call works once the
/// folder takes the pact.
#[tokio::test]
async fn a_pact_that_cannot_be_seeded_refuses_the_fold_for_a_retry() {
    let f = review_fixture().await;
    let on = MANIFEST.replace("status: stable\n", "status: stable\nreflection: on\n");
    f.draft("team", "alice", "MANIFEST.md", &on).await;
    let root = f.root.join("team");
    // A file where the folder would go: the seed cannot create it.
    std::fs::write(root.join("reflections"), "in the way").unwrap();
    let err = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("PACT.md could not be written"), "{err}");
    assert!(err.contains("still reviews changes"), "{err}");
    assert_eq!(
        std::fs::read_to_string(root.join("MANIFEST.md")).unwrap(),
        MANIFEST,
        "the switch did not land"
    );
    assert_eq!(review_key(&f, "team").as_deref(), Some("overlay"));
    assert_eq!(f.held("team", "alice").await.len(), 1, "the draft is held");

    std::fs::remove_file(root.join("reflections")).unwrap();
    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        root.join("reflections/PACT.md").is_file(),
        "the retry seeds it"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("MANIFEST.md")).unwrap(),
        on
    );
}

/// The seed comes before the rooms close: a fold whose pact cannot be seeded
/// refuses with nothing changed, so a room that was open stays open. A fold
/// that closed the rooms first would cut a co-editing session for a fold that
/// then did not happen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seed_refusal_closes_no_room() {
    let f = review_fixture().await;
    let sessions = CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    let on = MANIFEST.replace("status: stable\n", "status: stable\nreflection: on\n");
    f.draft("team", "alice", "MANIFEST.md", &on).await;
    let _joined = sessions.join("team", "plan", None).await.unwrap();
    assert_eq!(sessions.session_count().await, 1, "the room is open");
    // A file where the folder would go: the seed cannot create it.
    std::fs::write(f.root.join("team").join("reflections"), "in the way").unwrap();

    let err = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err()
        .to_string();

    assert!(err.contains("PACT.md could not be written"), "{err}");
    assert_eq!(
        sessions.session_count().await,
        1,
        "the refused fold left the room open"
    );
}

/// One draft, two writers, one lock.
///
/// A draft has no file in the domain's folder, so the base file's lock - which
/// the capture and the delete arms used to take - is contended by nobody at
/// all, while the edit and the save take the draft's own mirror path. Two
/// writers of one draft then hold two different mutexes and neither waits: the
/// capture's row lands, its receipt says so, and the edit that had already read
/// the older text writes that text back over it. Nothing refuses, nothing
/// warns, and the captured document is gone.
///
/// The interleaving is made a fact rather than a coincidence by
/// `Engine::hold_next_draft_edit`: the edit sleeps between reading the draft
/// and writing it back, which is exactly the window the lost update lives in.
/// Both orders are legal once the arms share a lock, and both end the same way
/// - the capture replaces the whole document, and an edit guarded by a checksum
/// taken before it is refused as stale rather than landing on top - so the
/// assertion is about the text, not about which of the two answered first.
#[tokio::test]
async fn a_capture_and_an_edit_of_one_draft_serialize() {
    let f = review_fixture().await;
    let alice = account("alice");
    let agent = Some("claude-code/2.0-for-alice");

    // Alice holds a draft of the team's plan, and has read it.
    f.engine
        .edit_engram_as(
            &EditParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                operation: "append".to_string(),
                content: Some("- [decision] alice starts a draft #team".to_string()),
                key: None,
                value: None,
                values: None,
                find_text: None,
                expected_replacements: None,
                section: None,
                include_subsections: false,
                expected_checksum: None,
                ack_scope: None,
                share_link: None,
                model: None,
            },
            agent,
            &alice,
        )
        .await
        .unwrap();
    let read = f.engine.read_engram(&read("plan"), &alice).await.unwrap();
    let checksum = read["checksum"].as_str().unwrap().to_string();

    // Her agent captures over the same draft while a second edit of it is in
    // flight, and the edit is held open in its read-modify-write window.
    f.engine.hold_next_draft_edit(150);
    let capture_params = WriteParams {
        overwrite: true,
        ..write_params(
            "team",
            "Plan",
            "- [decision] the capture replaced the whole draft #team",
        )
    };
    let edit_params = EditParams {
        identifier: "plan".to_string(),
        domain: "team".to_string(),
        operation: "append".to_string(),
        content: Some("- [decision] the edit appended to the older text #team".to_string()),
        key: None,
        value: None,
        values: None,
        find_text: None,
        expected_replacements: None,
        section: None,
        include_subsections: false,
        expected_checksum: Some(checksum),
        ack_scope: None,
        share_link: None,
        model: None,
    };
    let capture = f.engine.write_engram_as(&capture_params, agent, &alice);
    let edit = f.engine.edit_engram_as(&edit_params, agent, &alice);
    let (edited, captured) = tokio::join!(edit, capture);

    let captured = captured.expect("the capture lands");
    assert_eq!(captured["draft"], serde_json::json!(true));
    if let Err(e) = &edited {
        let message = e.to_string();
        assert!(
            message.contains("stale"),
            "the loser is told its text moved under it, not something else: {message}"
        );
    }

    let held = f.held("team", "alice").await;
    let plan = held
        .iter()
        .find(|(path, _, _)| path == "plan.md")
        .expect("alice still holds her draft of the plan");
    assert!(
        plan.1.contains("the capture replaced the whole draft"),
        "the capture said it landed, so it landed: {}",
        plan.1
    );
    assert!(
        !plan.1.contains("the edit appended to the older text"),
        "and an edit that read the draft before the capture cannot write its \
         older text back over it: {}",
        plan.1
    );
}

/// draft, is mirrored where a wipe can bring it back, and is visible to its
/// author and to nobody else.
///
/// Both write shapes are here because they reach the store by different
/// routes: a create builds its markdown and indexes it, an edit reads the
/// current text and writes the result back.
#[tokio::test]
async fn overlay_writes_never_touch_the_tree_and_reads_shadow_per_actor() {
    let f = review_fixture().await;
    let before = f.tree("team");
    let alice = account("alice");

    let created = f
        .engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] a page only alice has #team"),
            Some("claude-code/2.0-for-alice"),
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(created["permalink"], serde_json::json!("fresh"));

    f.engine
        .edit_engram_as(
            &EditParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                operation: "append".to_string(),
                content: Some("- [decision] and alice would add this #team".to_string()),
                key: None,
                value: None,
                values: None,
                find_text: None,
                expected_replacements: None,
                section: None,
                include_subsections: false,
                expected_checksum: None,
                ack_scope: None,
                share_link: None,
                model: None,
            },
            Some("claude-code/2.0-for-alice"),
            &alice,
        )
        .await
        .unwrap();

    assert_eq!(
        f.tree("team"),
        before,
        "the folder on disk still says exactly what the team reviewed"
    );

    let held = f.held("team", "alice").await;
    let paths: Vec<&str> = held.iter().map(|(p, _, _)| p.as_str()).collect();
    assert_eq!(
        paths,
        vec!["fresh.md", "plan.md"],
        "both writes landed in alice's own draft: {held:?}"
    );
    assert!(
        held[1].1.contains("alice would add this"),
        "the edit joined her draft of the base row: {held:?}"
    );
    assert!(
        held[0].1.starts_with("---"),
        "a draft row carries the whole document, frontmatter included, because \
         nothing on disk holds it: {held:?}"
    );

    // Mirrored, in the order and shape a restore reads back.
    let mirrored = overlay_journal::journal_entries(&f.state, "team");
    let names: Vec<(String, String)> = mirrored
        .entries
        .iter()
        .map(|e| (e.actor.clone(), e.path.clone()))
        .collect();
    assert_eq!(
        names,
        vec![
            ("alice".to_string(), "fresh.md".to_string()),
            ("alice".to_string(), "plan.md".to_string()),
        ],
        "every draft is mirrored where a wipe can bring it back"
    );

    // Shadowing: alice reads her own, everybody else reads the tree.
    assert!(
        f.reads("plan", &alice)
            .await
            .unwrap()
            .contains("alice would add this"),
        "alice reads her draft of the path"
    );
    let bob = f.reads("plan", &account("bob")).await.unwrap();
    assert!(
        bob.contains("as the team has it") && !bob.contains("alice would add this"),
        "bob reads what the team reviewed: {bob}"
    );
    assert!(
        f.reads("fresh", &alice).await.is_ok(),
        "alice reads the page only she has"
    );
    let miss = f.reads("fresh", &account("bob")).await.unwrap_err();
    assert!(
        miss.contains("no engram 'fresh' in domain 'team'"),
        "and for bob it is the miss an engram nobody wrote produces: {miss}"
    );
}

/// A delete in review mode is that actor's draft deletion: the file stays, the
/// base row stays, and the path reads as absent for its author alone.
#[tokio::test]
async fn a_delete_is_a_tombstone_only_its_author_sees() {
    let f = review_fixture().await;
    let before = f.tree("team");
    let alice = account("alice");

    let receipt = f
        .engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            Some("claude-code/2.0-for-alice"),
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(receipt["deleted"], serde_json::json!(true));
    assert_eq!(
        receipt["draft"],
        serde_json::json!(true),
        "the receipt says the deletion is a draft: {receipt}"
    );

    assert_eq!(f.tree("team"), before, "the file is still on disk");
    let held = f.held("team", "alice").await;
    assert_eq!(held.len(), 1, "alice holds one row: {held:?}");
    assert_eq!(held[0].0, "plan.md");
    assert!(held[0].2, "and it is a tombstone");

    // A tombstone is chunkless, exactly as the journal restore writes one, so
    // the two shapes are one shape and a deleted draft never sits in the
    // embedding backlog.
    let backlog = {
        let store = f.store.lock().await;
        store
            .chunks_needing_embedding("test-model", None, 100, None)
            .await
            .unwrap()
    };
    assert_eq!(
        backlog
            .iter()
            .filter(|job| job.text.contains("as the team has it"))
            .count(),
        1,
        "only the base row's chunks are in the backlog: {:?}",
        backlog.iter().map(|j| &j.text).collect::<Vec<_>>()
    );

    let miss = f.reads("plan", &alice).await.unwrap_err();
    assert!(
        miss.contains("no engram 'plan' in domain 'team'"),
        "the path reads as absent for alice, in the words an engram nobody wrote \
         produces: {miss}"
    );
    assert!(
        f.reads("plan", &account("bob"))
            .await
            .unwrap()
            .contains("as the team has it"),
        "and it is still there for everybody else"
    );
    // The mirror carries the deletion, so a wipe brings it back as one.
    let mirrored = overlay_journal::journal_entries(&f.state, "team");
    assert_eq!(mirrored.entries.len(), 1);
    assert_eq!(
        mirrored.entries[0].content, None,
        "a tombstone mirrors no content"
    );
}

/// No identity, no draft: a write on a domain that reviews changes has nowhere
/// to land, and the refusal teaches how to connect rather than failing blankly
/// or - far worse - falling through onto the base row.
#[tokio::test]
async fn no_identity_no_overlay_writes_refuse_with_teaching_text() {
    let f = review_fixture().await;
    let before = f.tree("team");

    let err = f
        .engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] nobody in particular #team"),
            None,
            &Scope::Anonymous,
        )
        .await
        .expect_err("a write with no identity is refused");
    assert_eq!(
        err.to_string(),
        crystalline_service::OVERLAY_NEEDS_IDENTITY,
        "the refusal is the teaching sentence, verbatim"
    );

    let edit_err = f
        .engine
        .edit_engram_as(
            &EditParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                operation: "append".to_string(),
                content: Some("- [decision] nobody in particular #team".to_string()),
                key: None,
                value: None,
                values: None,
                find_text: None,
                expected_replacements: None,
                section: None,
                include_subsections: false,
                expected_checksum: None,
                ack_scope: None,
                share_link: None,
                model: None,
            },
            None,
            &Scope::Anonymous,
        )
        .await
        .expect_err("and so is an edit");
    assert_eq!(
        edit_err.to_string(),
        crystalline_service::OVERLAY_NEEDS_IDENTITY
    );

    assert_eq!(f.tree("team"), before, "nothing reached the tree");
    assert!(
        f.held("team", "").await.is_empty() && f.held("team", "anonymous").await.is_empty(),
        "and nothing reached a draft either"
    );
    assert!(
        overlay_journal::journal_entries(&f.state, "team")
            .entries
            .is_empty(),
        "and nothing was mirrored"
    );
    let base = f.reads("plan", &Scope::Unrestricted).await.unwrap();
    assert!(
        !base.contains("nobody in particular"),
        "the base row is untouched: {base}"
    );
}

/// The machine owner is an actor like any other. Whoever runs the CLI, the
/// control socket or a local stdio session drafts under the owner key rather
/// than writing straight through the review the domain asked for.
#[tokio::test]
async fn the_machine_owner_writes_the_owner_overlay() {
    let f = review_fixture().await;
    let before = f.tree("team");

    f.engine
        .write_engram(&write_params(
            "team",
            "Fresh",
            "- [idea] the owner's own #team",
        ))
        .await
        .unwrap();

    assert_eq!(f.tree("team"), before, "not even the owner writes the tree");
    let held = f.held("team", "owner").await;
    assert_eq!(held.len(), 1, "the owner holds one draft: {held:?}");
    assert_eq!(held[0].0, "fresh.md");
    assert!(
        f.reads("fresh", &account("alice")).await.is_err(),
        "and it is the owner's alone"
    );
}

/// In review mode a draft belongs to the account that wrote it, so the
/// provenance is the composed acting actor the surface resolved - the harness
/// and the human behind it - and a configured `identity.actor` no longer
/// outranks it. On a direct domain the setting still wins, which is what makes
/// this a property of the mode rather than a change to provenance everywhere.
#[tokio::test]
async fn an_overlay_write_records_the_composed_actor_as_provenance() {
    let f = review_fixture().await;
    f.engine
        .configure(&ConfigureAction::Set {
            key: "identity.actor".to_string(),
            value: "the-house-style".to_string(),
        })
        .await
        .unwrap();

    f.engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] a page only alice has #team"),
            Some("claude-code/2.0-for-alice"),
            &account("alice"),
        )
        .await
        .unwrap();
    let held = f.held("team", "alice").await;
    assert!(
        held[0].1.contains("by: claude-code/2.0-for-alice"),
        "the draft is the account's, so the composed actor is what it records: {}",
        held[0].1
    );

    // The same configuration, on a domain that takes changes directly.
    let direct = fixture().await;
    direct
        .engine
        .configure(&ConfigureAction::Set {
            key: "identity.actor".to_string(),
            value: "the-house-style".to_string(),
        })
        .await
        .unwrap();
    direct
        .engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] written straight through #team"),
            Some("claude-code/2.0-for-alice"),
            &account("alice"),
        )
        .await
        .unwrap();
    let written = std::fs::read_to_string(direct.domain_root("team").join("fresh.md")).unwrap();
    assert!(
        written.contains("by: the-house-style"),
        "a direct domain still honours the configured actor: {written}"
    );
}

/// A draft is a write like any other from the caller's side: the receipt says
/// it is a draft, and the capture advisory that rides on a write receipt finds
/// the neighbours it would have found.
///
/// The provider is the whole reason this test can assert anything: without one
/// `attach_similar` returns before it probes, and a test that only re-checked
/// `draft` after the call would pass against a probe that never ran.
///
/// Two shapes, because they reach the title differently and one of them was
/// broken: a create carries its own title in the probe, while an edit looks the
/// title up - and for an engram that exists only as this actor's draft there is
/// no base row to look it up in.
#[tokio::test]
async fn a_write_receipt_says_draft_and_still_carries_similar() {
    let f = review_fixture_with_provider().await;
    let alice = account("alice");
    let who = Some("claude-code/2.0-for-alice");
    // The neighbour the advisory should find: a base engram the team has, on
    // the same topic. Base rather than a second draft because search is the
    // base dimension until Task 5 threads the actor through it, which is
    // exactly what makes this the honest shape to assert today.
    std::fs::write(
        f.domain_root("team").join("retry-backoff.md"),
        RETRY_NEIGHBOUR,
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();

    let mut created = f
        .engine
        .write_engram_as(
            &write_params("team", "Retry queue gotcha", RETRY_BODY),
            who,
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(
        created["draft"],
        serde_json::json!(true),
        "the receipt says where the write landed: {created}"
    );

    // Drained here rather than waited on: with no embed worker wired there is
    // nothing listening for the write's nudge, so the pass is run directly.
    f.engine.embed_pending().await.unwrap();

    // `attach_similar` is what the MCP and REST surfaces hang on a write
    // receipt; the engine verb hands the receipt back and the surface decorates
    // it, so the probe runs here exactly as it does there.
    f.engine
        .attach_similar(
            &mut created,
            SimilarProbe::Write {
                title: "Retry queue gotcha",
                description: None,
                body: RETRY_BODY,
            },
            &alice,
        )
        .await;
    let neighbours: Vec<&str> = created["similar"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|r| r["permalink"].as_str().unwrap_or_default())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        neighbours.contains(&"retry-backoff-lesson"),
        "the advisory found the neighbour the team already has: {created}"
    );
    assert_eq!(
        created["draft"],
        serde_json::json!(true),
        "and it left the receipt saying the write is a draft: {created}"
    );

    // An EDIT of an engram that exists only as alice's draft. The probe has to
    // read its title, and a base-row lookup finds nothing there - which used to
    // skip the advisory without a word.
    let mut edited = f
        .engine
        .edit_engram_as(
            &EditParams {
                identifier: "retry-queue-gotcha".to_string(),
                domain: "team".to_string(),
                operation: "append".to_string(),
                content: Some("- [decision] raising the ttl drained the queue #team".to_string()),
                key: None,
                value: None,
                values: None,
                find_text: None,
                expected_replacements: None,
                section: None,
                include_subsections: false,
                expected_checksum: None,
                ack_scope: None,
                share_link: None,
                model: None,
            },
            who,
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(edited["draft"], serde_json::json!(true), "{edited}");
    f.engine.embed_pending().await.unwrap();
    f.engine
        .attach_similar(
            &mut edited,
            SimilarProbe::Edit {
                // Over the probe's own eighty-character floor with the title in
                // front of it, or the advisory would be skipped for a reason
                // that has nothing to do with the draft.
                new_text: "raising the dead-letter ttl drained the retry queue and the backoff stopped doubling past its cap",
            },
            &alice,
        )
        .await;
    let after: Vec<&str> = edited["similar"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|r| r["permalink"].as_str().unwrap_or_default())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        after.contains(&"retry-backoff-lesson"),
        "an edit of a draft-only engram probes like any other edit: {edited}"
    );

    // And the other half, which needed the actor threaded into search: a draft
    // finding another draft. Both of these exist only in alice's overlay - no
    // file on disk is about docking clamps at all - so a base-only advisory has
    // nothing to answer with, which is exactly what a writer in review mode
    // would have been told about every neighbour they had.
    let probe = |session: &Scope, title: &str, body: &str| {
        let engine = f.engine.clone();
        let session = session.clone();
        let title = title.to_string();
        let body = body.to_string();
        async move {
            let mut receipt = engine
                .write_engram_as(&write_params("team", &title, &body), who, &session)
                .await
                .unwrap();
            engine.embed_pending().await.unwrap();
            engine
                .attach_similar(
                    &mut receipt,
                    SimilarProbe::Write {
                        title: &title,
                        description: None,
                        body: &body,
                    },
                    &session,
                )
                .await;
            receipt
        }
    };
    probe(
        &alice,
        "Docking clamps",
        "- [decision] the docking clamp holds the bay through the thrust burn #team",
    )
    .await;
    let second = probe(
        &alice,
        "Clamp seating",
        "- [decision] the clamps seat before thrust and the bay reports it #team",
    )
    .await;
    let alices: Vec<&str> = second["similar"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|r| r["permalink"].as_str().unwrap_or_default())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        alices.contains(&"docking-clamps"),
        "one draft is a neighbour of the next, for their own author: {second}"
    );

    // And for nobody else. Bob writes on the same topic and is told nothing
    // about what alice is drafting.
    let bobs_receipt = probe(
        &account("bob"),
        "Clamp inspection",
        "- [decision] the bay clamps are inspected after every thrust test #team",
    )
    .await;
    let bobs: Vec<&str> = bobs_receipt["similar"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|r| r["permalink"].as_str().unwrap_or_default())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !bobs
            .iter()
            .any(|p| p.starts_with("docking-clamps") || p.starts_with("clamp-seating")),
        "and another actor's drafts are no part of his advisory: {bobs_receipt}"
    );
}

/// The other four write verbs, in one test, because the failure they share is
/// the one this whole mode exists to prevent: a verb nobody routed writes
/// straight through the review the domain asked for, and nothing else in the
/// wave would notice.
///
/// Save, retire and restore each join the actor's draft of the path they name;
/// a move is a tombstone at the source and an entry at the destination, which
/// is the shape a rename in review mode has to take - the reviewed file stays
/// where the team put it, and this actor sees the engram at its new address.
#[tokio::test]
async fn every_write_verb_lands_in_the_draft_and_none_of_them_touches_the_tree() {
    let f = review_fixture().await;
    let before = f.tree("team");
    let alice = account("alice");
    let who = Some("claude-code/2.0-for-alice");

    // -- save: the whole document, verbatim, against the checksum alice read --
    let read = f.engine.read_engram(&read("plan"), &alice).await.unwrap();
    let saved = f
        .engine
        .save_engram(
            &crystalline_service::params::SaveParams {
                domain: "team".to_string(),
                identifier: "plan".to_string(),
                content: PLAN.replace("as the team has it", "as alice saved it"),
                expected_checksum: read["checksum"].as_str().unwrap().to_string(),
            },
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(saved["draft"], serde_json::json!(true), "{saved}");
    assert!(
        f.reads("plan", &alice)
            .await
            .unwrap()
            .contains("as alice saved it"),
        "the save joined alice's draft"
    );

    // -- retire: the guided status edit, on the draft she now holds --
    let retired = f
        .engine
        .retire_engram_as(
            &crystalline_service::params::RetireParams {
                domain: "team".to_string(),
                identifier: "plan".to_string(),
                status: "archived".to_string(),
                successor: None,
                valid_to: None,
            },
            who,
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(retired["draft"], serde_json::json!(true), "{retired}");
    assert!(
        f.reads("plan", &alice)
            .await
            .unwrap()
            .contains("status: archived"),
        "the retirement joined the same draft"
    );

    // -- move: a tombstone where the team's file is, an entry where alice
    //    now looks for it --
    let moved = f
        .engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                destination: "archive/plan.md".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(moved["draft"], serde_json::json!(true), "{moved}");
    let held = f.held("team", "alice").await;
    let shape: Vec<(&str, bool)> = held
        .iter()
        .map(|(path, _, tomb)| (path.as_str(), *tomb))
        .collect();
    assert_eq!(
        shape,
        vec![("archive/plan.md", false), ("plan.md", true)],
        "a move is a tombstone at the source and an entry at the destination: {held:?}"
    );
    // The tombstone is about the PATH: nothing of the team's shows through at
    // `plan.md` for her any more. The address is a different question, and it
    // travelled with the document she moved, which is what the read below says.
    assert!(
        f.reads("plan.md", &alice).await.is_err(),
        "alice no longer sees it where the team's file is"
    );
    assert!(
        f.reads("plan", &alice)
            .await
            .expect("while the address finds her draft where she moved it")
            .contains("status: archived"),
        "which is her own copy rather than the team's"
    );
    assert!(
        f.reads("plan", &account("bob"))
            .await
            .unwrap()
            .contains("as the team has it"),
        "and bob still does"
    );

    // -- restore: the room-recovery verb, into the draft rather than the tree --
    f.engine
        .restore_engram("team", "recovered.md", ALICE_NEW, &alice)
        .await
        .unwrap();
    assert!(
        f.reads("fresh", &alice).await.is_ok(),
        "the restored document is alice's draft"
    );

    assert_eq!(
        f.tree("team"),
        before,
        "and not one of the four moved a single byte on disk"
    );
    // Everything alice holds is mirrored, so a wipe brings all of it back.
    let mirrored: Vec<(String, Option<bool>)> = overlay_journal::journal_entries(&f.state, "team")
        .entries
        .into_iter()
        .map(|e| (e.path, e.content.map(|_| true)))
        .collect();
    assert_eq!(
        mirrored,
        vec![
            ("archive/plan.md".to_string(), Some(true)),
            ("plan.md".to_string(), None),
            ("recovered.md".to_string(), Some(true)),
        ],
        "every draft and the one deletion are mirrored"
    );
}

// --- the registered-set screen composes ahead of the actor dimension --------

/// The review-mode domain again, made private to `owner` with `alice` invited
/// and `out` a signed-in stranger, plus a `ghost` domain the index holds rows
/// for and nobody registered.
async fn screened_fixture() -> Fixture {
    let f = review_fixture().await;
    let auth = Arc::new(
        crystalline_service::rest::AuthStore::open(&f.root.join("web-auth.db"))
            .await
            .unwrap(),
    );
    for name in ["keeper", "alice", "out"] {
        auth.add_user(
            name,
            name,
            None,
            crystalline_service::rest::Role::Editor,
            "pw1234567890",
        )
        .await
        .unwrap();
    }
    auth.set_domain_visibility("team", true, "keeper")
        .await
        .unwrap();
    auth.upsert_domain_member(
        "team",
        "alice",
        crystalline_service::rest::MemberLevel::Editor,
        None,
        "keeper",
    )
    .await
    .unwrap();
    f.engine
        .set_domain_access(Arc::new(crystalline_service::DomainAccess::new(auth)));
    f
}

/// A draft at a path no base row holds does not answer to that path without
/// `.md`, the same way a base row does not: a domain-scoped identifier is a
/// permalink or a title (#111).
#[tokio::test]
async fn a_draft_does_not_resolve_by_its_path_without_md() {
    let f = review_fixture().await;
    let alice = account("alice");
    f.draft("team", "alice", "notes/Fresh Idea.md", ALICE_NEW)
        .await;
    let miss = f
        .reads("notes/Fresh Idea", &alice)
        .await
        .expect_err("a path without .md is no identifier");
    assert!(
        miss.starts_with("no engram 'notes/Fresh Idea' in domain 'team'"),
        "{miss}"
    );
    // Her draft still answers to its permalink.
    let text = f
        .reads("fresh", &alice)
        .await
        .expect("alice reads her draft by its permalink");
    assert!(text.contains("a page only alice has"), "{text}");
}

/// A `crystalline://` URL addresses a permalink and nothing else, on a draft
/// as on a base row: a draft renamed in place does not answer its old address
/// through its file's path, which is what keeps a co-editing room over a
/// draft from finding it again under its old key. A bare identifier does not
/// reach it through the path either (#111).
#[tokio::test]
async fn a_url_never_reaches_a_draft_through_its_path() {
    let f = review_fixture().await;
    let alice = account("alice");
    let renamed = |permalink: &str| {
        ALICE_NEW
            .replace("permalink: fresh", &format!("permalink: {permalink}"))
            .replace("title: Fresh", "title: Renamed Page")
            .replace("# Fresh", "# Renamed Page")
    };
    f.draft("team", "alice", "fresh.md", &renamed("renamed"))
        .await;
    f.draft(
        "team",
        "alice",
        "notes/Fresh Idea.md",
        &renamed("renamed-idea"),
    )
    .await;
    for identifier in [
        "crystalline://team/fresh",
        "crystalline://team/notes/Fresh Idea",
    ] {
        let miss = f
            .reads(identifier, &alice)
            .await
            .expect_err("a URL names a permalink, never a path");
        assert!(miss.contains("no engram"), "{identifier}: {miss}");
    }
    // A bare identifier is a permalink or a title, on a draft as on a base
    // row: the old permalink of a draft renamed in place misses, and so does
    // the bare path without `.md`.
    for identifier in ["fresh", "notes/Fresh Idea"] {
        let miss = f
            .reads(identifier, &alice)
            .await
            .expect_err("no draft holds this permalink or title");
        assert!(
            miss.contains(&format!("no engram '{identifier}' in domain 'team'")),
            "{identifier}: {miss}"
        );
    }
    // The drafts answer to their permalinks.
    let text = f
        .reads("renamed-idea", &alice)
        .await
        .expect("the permalink reaches the draft");
    assert!(text.contains("a page only alice has"), "{text}");
}

/// A miss at a URL names the permalink, the way the resolver's own URL miss
/// does, also where the reader's tombstone is what answers (#111). read_engram
/// and edit_engram share the rule: both print the bare permalink, never the
/// crystalline:// URL the caller passed.
#[tokio::test]
async fn a_tombstoned_url_miss_names_the_bare_permalink() {
    let f = review_fixture().await;
    let alice = account("alice");
    let agent = Some("claude-code/2.0-for-alice");
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            agent,
            &alice,
        )
        .await
        .unwrap();
    let err = f
        .engine
        .edit_engram_as(
            &EditParams {
                identifier: "crystalline://team/plan".to_string(),
                domain: "team".to_string(),
                operation: "append".to_string(),
                content: Some("- [decision] after the deletion #team".to_string()),
                key: None,
                value: None,
                values: None,
                find_text: None,
                expected_replacements: None,
                section: None,
                include_subsections: false,
                expected_checksum: None,
                ack_scope: None,
                share_link: None,
                model: None,
            },
            agent,
            &alice,
        )
        .await
        .expect_err("her deletion holds at the URL");
    assert_eq!(err.to_string(), "no engram 'plan' in domain 'team'");

    // read_engram resolves through a different path than edit_engram
    // (`Engine::resolve_shadowed` rather than `DomainView::resolve`), but the
    // wording is the reader's, not the resolver's, so it must match exactly.
    let read_err = f
        .engine
        .read_engram(
            &ReadParams {
                identifier: "crystalline://team/plan".to_string(),
                domain: None,
                share_link: None,
                include_images: None,
            },
            &alice,
        )
        .await
        .expect_err("her deletion holds at the URL for read_engram too");
    assert_eq!(read_err.to_string(), "no engram 'plan' in domain 'team'");
}

/// A draft is not a way around the domain screen. Alice's draft in a private
/// domain reads for her and is the same nothing a stranger gets about every
/// other engram in there - and, crucially, about the domain itself.
#[tokio::test]
async fn a_draft_in_a_hidden_domain_is_invisible_to_a_reader_who_cannot_see_the_domain() {
    let f = screened_fixture().await;
    let alice = account("alice");
    f.engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] a page only alice has #team"),
            Some("claude-code/2.0-for-alice"),
            &alice,
        )
        .await
        .unwrap();
    assert!(
        f.reads("fresh", &alice).await.is_ok(),
        "alice, who is a member, reads her own draft"
    );

    // A draft the stranger holds themselves, written straight into the store
    // the way one left behind by an account whose membership was later
    // withdrawn would be. This is what makes the test sharp: with nothing of
    // their own in there, a stranger asking the overlay question first would
    // still find nothing, and the composition order would be untested.
    let stranger = account("out");
    f.draft("team", "out", "secret.md", ALICE_NEW).await;
    let mine = f
        .reads("fresh", &stranger)
        .await
        .expect_err("a draft of their own is no way back into a domain they may not see");
    assert!(
        mine.contains("no engram 'fresh' in domain 'team'"),
        "and it is the ordinary miss: {mine}"
    );

    // And the two shapes the domain itself holds, because they fail
    // differently: a draft over a base row, and one at a path the domain's
    // files never held.
    for identifier in ["fresh", "plan"] {
        let miss = f
            .reads(identifier, &stranger)
            .await
            .expect_err("a stranger reads nothing in a domain they may not see");
        assert!(
            miss.contains(&format!("no engram '{identifier}' in domain 'team'")),
            "and it is the miss an engram nobody wrote produces: {miss}"
        );
    }
    // `PLAN.md` slugifies to the base permalink `plan`: a reader who may see
    // the domain is told so, one who may not gets the plain miss, byte for byte.
    let hinted = f
        .reads("PLAN.md", &alice)
        .await
        .expect_err("PLAN.md is no path here");
    assert!(hinted.contains("Did you mean `plan`?"), "{hinted}");
    let plain = f
        .reads("PLAN.md", &stranger)
        .await
        .expect_err("a stranger reads nothing");
    assert_eq!(plain, "no engram 'PLAN.md' in domain 'team'");

    // The same question through the two graph verbs, anchored at the
    // stranger's OWN draft, because that is the anchor the screen has to
    // survive: the base lookup finds nothing there whoever asks, so a verb
    // that asked whose draft it is before asking whether the domain is
    // readable would resolve the anchor out of the stranger's own overlay and
    // answer with a slice. Visibility is a property of the reader on every
    // read surface, not on the ones that happen to have a base row to miss on.
    let anchor = "crystalline://team/fresh";
    let context = async |scope: Scope| {
        f.engine
            .build_context(
                &crystalline_service::params::ContextParams {
                    anchor: anchor.to_string(),
                    depth: Some(1),
                    domains: Vec::new(),
                    timeframe: None,
                    max_related: None,
                },
                &scope,
            )
            .await
    };
    let graph = async |scope: Scope| f.engine.graph_neighborhood(anchor, 1, 50, &scope).await;

    // Reachable for the member whose draft it is, so the misses below are the
    // screen answering rather than an anchor that was never there.
    assert!(
        context(alice.clone()).await.is_ok(),
        "alice, who is a member, anchors on her own draft"
    );
    assert!(graph(alice).await.is_ok(), "and draws it as a graph");

    for (verb, answer) in [
        ("build_context", context(stranger.clone()).await),
        ("graph_neighborhood", graph(stranger).await),
    ] {
        let miss = answer.err().unwrap_or_else(|| {
            panic!("{verb} answered a stranger about a domain they may not see")
        });
        assert!(
            miss.to_string()
                .contains("no engram 'fresh' in domain 'team'"),
            "{verb} gives the miss an engram nobody wrote produces, never an \
             empty slice: {miss}"
        );
    }
}

/// The other half of the same screen. A domain this instance has no
/// registration for is not an answer, and a draft sitting in one is not an
/// answer either - the rows are left in the index, they simply stop being
/// something a read can reach.
#[tokio::test]
async fn a_draft_in_an_unregistered_domain_is_not_an_answer() {
    let f = review_fixture().await;
    // A domain the index holds and the configuration does not: rows written
    // straight into the store, the way a domain removed from the config leaves
    // its rows behind.
    {
        let store = f.store.lock().await;
        let id = store
            .upsert_domain("ghost", None, DomainKind::Virtual)
            .await
            .unwrap();
        store
            .upsert_engram(id, &record(ALICE_NEW, "fresh.md"))
            .await
            .unwrap();
        store
            .upsert_overlay(id, "alice", &record(ALICE_DRAFT, "plan.md"))
            .await
            .unwrap();
    }

    let alice = account("alice");
    for scope in [&alice, &Scope::Unrestricted] {
        let miss = f
            .engine
            .read_engram(
                &ReadParams {
                    identifier: "plan".to_string(),
                    domain: Some("ghost".to_string()),
                    share_link: None,
                    include_images: None,
                },
                scope,
            )
            .await
            .expect_err("a domain nobody registered answers nothing, drafts included");
        assert!(
            miss.to_string()
                .contains("no engram 'plan' in domain 'ghost'"),
            "and it is the ordinary miss: {miss}"
        );
    }

    // The same question through the two graph verbs, anchored at the draft
    // itself: the sibling test above pins this for a domain the caller may
    // not see, and a domain nobody registered has to answer the same way.
    let anchor = "crystalline://ghost/plan";
    for scope in [alice.clone(), Scope::Unrestricted] {
        let context = f
            .engine
            .build_context(
                &crystalline_service::params::ContextParams {
                    anchor: anchor.to_string(),
                    depth: Some(1),
                    domains: Vec::new(),
                    timeframe: None,
                    max_related: None,
                },
                &scope,
            )
            .await
            .expect_err("build_context answers nothing for a domain nobody registered");
        assert!(
            context
                .to_string()
                .contains("no engram 'plan' in domain 'ghost'"),
            "and it is the ordinary miss: {context}"
        );
        let graph = f
            .engine
            .graph_neighborhood(anchor, 1, 50, &scope)
            .await
            .expect_err("graph_neighborhood answers nothing for a domain nobody registered");
        assert!(
            graph
                .to_string()
                .contains("no engram 'plan' in domain 'ghost'"),
            "and it is the ordinary miss: {graph}"
        );
    }
}

/// An overlay write on a domain the caller may not see is refused as an
/// unregistered one, not with the teaching sentence about review mode.
///
/// The surface gates are in front of the engine and would refuse this first;
/// the point is what the engine says when it is reached anyway, because
/// "this domain reviews changes before they land" is a fact about a domain the
/// caller must not learn exists.
#[tokio::test]
async fn an_overlay_write_on_a_hidden_domain_refuses_as_an_unknown_one() {
    let f = screened_fixture().await;
    let before = f.tree("team");

    let err = f
        .engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] a stranger's page #team"),
            Some("claude-code/2.0-for-out"),
            &account("out"),
        )
        .await
        .expect_err("a stranger's write is refused");
    let text = err.to_string();
    assert!(
        text.contains("domain 'team' not registered"),
        "refused as an unregistered domain: {text}"
    );
    assert!(
        !text.contains("reviews changes before they land"),
        "and never with the sentence that says what kind of domain it is: {text}"
    );
    assert!(
        f.held("team", "out").await.is_empty(),
        "and no draft was written"
    );
    assert_eq!(f.tree("team"), before, "and nothing reached the tree");
}

/// Review mode is a key on a registration, so a domain in review mode is
/// registered by construction and the unregistered half of the screen can
/// never hide one.
///
/// The converse is the half worth pinning: a domain nobody registered reviews
/// nothing, so an unregistered name can never route a write into a draft of a
/// domain that does not exist.
#[tokio::test]
async fn review_mode_implies_a_registration_so_the_collector_never_hides_it() {
    let f = review_fixture().await;
    {
        let store = f.store.lock().await;
        store
            .upsert_domain("ghost", None, DomainKind::Virtual)
            .await
            .unwrap();
    }

    // The registered review-mode domain answers, so it is in neither half of
    // the screen.
    assert!(f.reads("plan", &account("alice")).await.is_ok());

    // The unregistered one reviews nothing: a write there is the unregistered
    // refusal every other verb gives it, never the review-mode sentence and
    // never a draft.
    let err = f
        .engine
        .write_engram_as(
            &write_params("ghost", "Fresh", "- [idea] into a domain nobody has #team"),
            Some("claude-code/2.0-for-alice"),
            &account("alice"),
        )
        .await
        .expect_err("a domain nobody registered takes no write at all");
    let text = err.to_string();
    assert!(
        text.contains("domain 'ghost' not registered"),
        "the ordinary unregistered refusal: {text}"
    );
    assert!(
        !text.contains("reviews changes before they land"),
        "and nothing about review mode: {text}"
    );
}

/// The tree an agent navigates by is this reader's tree: their drafts describe
/// the rows they are drafting, their deletions leave it, and a draft at a path
/// the domain's files never held is in it - folder and all.
#[tokio::test]
async fn a_browse_level_is_drawn_from_the_readers_own_drafts() {
    let f = review_fixture().await;
    let alice = account("alice");
    let who = Some("claude-code/2.0-for-alice");

    // A draft over the base row, retitled, and a draft in a folder nobody has.
    f.engine
        .save_engram(
            &crystalline_service::params::SaveParams {
                domain: "team".to_string(),
                identifier: "plan".to_string(),
                content: PLAN.replace("title: Plan", "title: Alice's Plan"),
                expected_checksum:
                    f.engine.read_engram(&read("plan"), &alice).await.unwrap()["checksum"]
                        .as_str()
                        .unwrap()
                        .to_string(),
            },
            &alice,
        )
        .await
        .unwrap();
    f.engine
        .write_engram_as(
            &WriteParams {
                folder: Some("notes".to_string()),
                ..write_params("team", "Fresh", "- [idea] a page only alice has #team")
            },
            who,
            &alice,
        )
        .await
        .unwrap();

    let browse = |scope: Scope| {
        let engine = f.engine.clone();
        async move {
            engine
                .browse_domain(
                    &crystalline_service::params::BrowseParams {
                        domain: "team".to_string(),
                        path: None,
                        depth: None,
                        glob: None,
                    },
                    &scope,
                )
                .await
                .unwrap()
        }
    };

    let mine = browse(alice.clone()).await;
    let titles: Vec<&str> = mine["engrams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["title"].as_str().unwrap())
        .collect();
    assert!(
        titles.contains(&"Alice's Plan"),
        "her draft describes the row she is drafting: {mine}"
    );
    assert_eq!(
        mine["folders"],
        serde_json::json!(["notes"]),
        "and the folder her new draft sits in is in her tree: {mine}"
    );

    let theirs = browse(account("bob")).await;
    let their_titles: Vec<&str> = theirs["engrams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["title"].as_str().unwrap())
        .collect();
    assert!(
        their_titles.contains(&"Plan") && !their_titles.contains(&"Alice's Plan"),
        "bob's tree is the one the team reviewed: {theirs}"
    );
    assert_eq!(
        theirs["folders"],
        serde_json::json!([]),
        "and it has no folder alice invented: {theirs}"
    );

    // A deletion leaves the level, for its author alone.
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            who,
            &alice,
        )
        .await
        .unwrap();
    let after = browse(alice).await;
    let paths: Vec<&str> = after["engrams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert!(
        !paths.contains(&"plan.md"),
        "the path she deleted is not in her tree: {after}"
    );
    assert_eq!(
        after["total"],
        serde_json::json!(paths.len()),
        "and the level's own count says the same: {after}"
    );
    assert!(
        browse(account("bob")).await["engrams"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["path"] == "plan.md"),
        "while it is still in everybody else's"
    );
}

// --- a mirror that fails never unsays a row that landed ---------------------

/// A second base engram, so a test can move one path and delete another
/// without the two getting in each other's way.
const NOTES: &str = "---\ntype: engram\ntitle: Notes\npermalink: notes\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-02\n---\n\n# Notes\n\n- [decision] the notes as the team has them #team\n";

/// An engram with enough observations to split one out of.
const RICH_BODY: &str = "- [decision] the first thing #team\n- [decision] the second thing #team\n- [idea] the third thing #team\n- [idea] the fourth thing #team";

/// A file where the domain's journal folder belongs, so every mirror write
/// under it fails. Deterministic, and portable in a way a `chmod` is not: root
/// ignores a mode and Windows has no such mode, while nothing anywhere can
/// create a folder inside a file.
fn break_the_mirror(state: &std::path::Path, domain: &str) {
    std::fs::create_dir_all(state.join("overlays")).unwrap();
    std::fs::write(state.join("overlays").join(domain), b"not a folder").unwrap();
}

/// The invariant a routed write cannot be trusted without: **a row that landed
/// is never reported as unwritten.**
///
/// The journal is written after the row, so a mirror that fails leaves a draft
/// in the index with no copy the next `reindex --wipe` could bring back. That
/// is worth saying out loud and it is not worth unsaying the write for: a verb
/// that reported failure would have three callers act on a lie - a split would
/// delete the engram holding the moved observations, a move's rollback would
/// undo a move that happened, and a delete would be unretryable because the
/// tombstone it claims it did not write is there.
///
/// So the row's success is the answer and the mirror's failure rides along as a
/// warning, on the receipt and in the log. Four verbs here, one each for the
/// two row shapes a draft has: create and edit write a draft, move writes a
/// tombstone and an entry, delete writes a tombstone.
#[tokio::test]
async fn a_mirror_that_fails_never_unsays_a_draft_that_landed() {
    let f = review_fixture().await;
    std::fs::write(f.domain_root("team").join("notes.md"), NOTES).unwrap();
    f.engine.sync(None).await.unwrap();
    let alice = account("alice");
    let who = Some("claude-code/2.0-for-alice");
    break_the_mirror(&f.state, "team");

    let warns = |receipt: &serde_json::Value, path: &str| {
        let text = receipt["draft_warning"]
            .as_str()
            .unwrap_or_else(|| panic!("the receipt carries the mirror's failure: {receipt}"))
            .to_string();
        assert!(
            text.contains(path) && text.contains("reindex --wipe"),
            "and the warning names the draft and what it costs: {text}"
        );
    };

    // -- create --
    let created = f
        .engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] a page only alice has #team"),
            who,
            &alice,
        )
        .await
        .expect("a draft whose mirror failed still landed");
    assert_eq!(created["draft"], serde_json::json!(true));
    warns(&created, "fresh.md");

    // -- edit --
    let edited = f
        .engine
        .edit_engram_as(
            &EditParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                operation: "append".to_string(),
                content: Some("- [decision] and alice would add this #team".to_string()),
                key: None,
                value: None,
                values: None,
                find_text: None,
                expected_replacements: None,
                section: None,
                include_subsections: false,
                expected_checksum: None,
                ack_scope: None,
                share_link: None,
                model: None,
            },
            who,
            &alice,
        )
        .await
        .expect("an edit whose mirror failed still landed");
    warns(&edited, "plan.md");

    // -- move: a tombstone at the source and an entry at the destination --
    let moved = f
        .engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                destination: "archive/plan.md".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &alice,
        )
        .await
        .expect("a move whose mirror failed still landed");
    warns(&moved, "archive/plan.md");

    // -- delete --
    let deleted = f
        .engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "notes".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            who,
            &alice,
        )
        .await
        .expect("a deletion whose mirror failed still landed");
    assert_eq!(deleted["deleted"], serde_json::json!(true));
    warns(&deleted, "notes.md");

    // Every row is where the receipts said it is.
    let held = f.held("team", "alice").await;
    let shape: Vec<(&str, bool)> = held
        .iter()
        .map(|(path, _, tomb)| (path.as_str(), *tomb))
        .collect();
    assert_eq!(
        shape,
        vec![
            ("archive/plan.md", false),
            ("fresh.md", false),
            ("notes.md", true),
            ("plan.md", true),
        ],
        "four writes, four rows: {held:?}"
    );
    assert!(
        f.reads("notes", &alice).await.is_err(),
        "the deletion is a deletion for her"
    );
    // The move is not a deletion, and the tombstone it left at the source does
    // not make it one: a document travels verbatim, so the address travelled to
    // `archive/plan.md` with it, and her own view is the one view that has to
    // find her own work where she put it.
    assert!(
        f.reads("plan", &alice)
            .await
            .expect("the address follows her draft")
            .contains("and alice would add this"),
        "and the move moved it rather than ending it"
    );

    // And nothing at all was mirrored, which the journal says rather than
    // reporting an empty one as nobody drafting.
    let mirrored = overlay_journal::journal_entries(&f.state, "team");
    assert!(mirrored.entries.is_empty());
    assert!(
        mirrored.unreadable,
        "the journal says it could not be read rather than that nobody is drafting"
    );
}

/// The one path in review mode that can lose a user's content, pinned: a split
/// whose source edit reports failure makes the split take the new engram back,
/// and the moved observations are then in neither engram.
///
/// The mirror is broken for the SOURCE's own entry alone, so the new engram's
/// write succeeds and the rollback is reachable - which a mirror broken for the
/// whole domain would not be, since the split would fail at its first write.
#[tokio::test]
async fn a_split_whose_mirror_fails_never_takes_the_new_engram_back() {
    let f = review_fixture().await;
    let alice = account("alice");
    let who = Some("claude-code/2.0-for-alice");

    f.engine
        .write_engram_as(&write_params("team", "Rich", RICH_BODY), who, &alice)
        .await
        .unwrap();
    // A folder where the source draft's mirror file belongs: this one entry
    // cannot be written and every other one can.
    let mirror = f.state.join("overlays/team/alice/rich.md");
    std::fs::remove_file(&mirror).unwrap();
    std::fs::create_dir_all(&mirror).unwrap();

    let source = f.engine.read_engram(&read("rich"), &alice).await.unwrap();
    let lines: Vec<usize> = source["observations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["line"].as_u64().unwrap() as usize)
        .take(1)
        .collect();
    let checksum = source["checksum"].as_str().unwrap().to_string();

    let split = f
        .engine
        .split_engram_as(
            &crystalline_service::params::SplitParams {
                domain: "team".to_string(),
                identifier: "rich".to_string(),
                title: "The Split Out Part".to_string(),
                folder: None,
                observations: lines,
                sections: Vec::new(),
                expected_checksum: Some(checksum),
            },
            who,
            &alice,
        )
        .await
        .expect("a split whose source mirror failed still landed both engrams");
    assert_eq!(
        split["draft"],
        serde_json::json!(true),
        "and its receipt says the split landed in a draft: {split}"
    );
    // The receipt half every other verb's mirror-failure test asserts
    // (`a_mirror_that_fails_never_unsays_a_draft_that_landed`), which this
    // one only asserted survival and `draft` for: the source's failed mirror
    // reaches `draft_warning` too, not only the row's survival.
    let warning = split["draft_warning"]
        .as_str()
        .unwrap_or_else(|| panic!("the receipt carries the source's mirror failure: {split}"));
    assert!(
        warning.contains("rich.md") && warning.contains("reindex --wipe"),
        "and the warning names the draft and what it costs: {warning}"
    );

    // Both engrams are alice's, and the moved observations are in exactly one
    // of them - which is the whole point: taking the new one back would have
    // left them in neither.
    let new = f
        .reads("the-split-out-part", &alice)
        .await
        .expect("the new engram is still there");
    assert!(
        new.contains("the first thing"),
        "the moved observation is in the new engram: {new}"
    );
    let rest = f.reads("rich", &alice).await.unwrap();
    assert!(
        !rest.contains("the first thing") && rest.contains("the second thing"),
        "and out of the source, which kept the rest: {rest}"
    );
}

/// Split is the fifth write verb, and in review mode both of its writes are
/// drafts: the engram it creates and the source it edits. Its receipt says so,
/// the tree does not move, and both rows are the splitter's alone.
#[tokio::test]
async fn a_split_in_review_mode_lands_both_engrams_as_drafts() {
    let f = review_fixture().await;
    let before = f.tree("team");
    let alice = account("alice");
    let who = Some("claude-code/2.0-for-alice");

    f.engine
        .write_engram_as(&write_params("team", "Rich", RICH_BODY), who, &alice)
        .await
        .unwrap();
    let source = f.engine.read_engram(&read("rich"), &alice).await.unwrap();
    let lines: Vec<usize> = source["observations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["line"].as_u64().unwrap() as usize)
        .take(1)
        .collect();

    let split = f
        .engine
        .split_engram_as(
            &crystalline_service::params::SplitParams {
                domain: "team".to_string(),
                identifier: "rich".to_string(),
                title: "The Split Out Part".to_string(),
                folder: None,
                observations: lines,
                sections: Vec::new(),
                expected_checksum: Some(source["checksum"].as_str().unwrap().to_string()),
            },
            who,
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(
        split["draft"],
        serde_json::json!(true),
        "the receipt says the split landed in a draft: {split}"
    );
    assert!(
        split.get("draft_warning").is_none(),
        "and says nothing about a mirror, because both were mirrored: {split}"
    );

    assert_eq!(f.tree("team"), before, "neither write reached the tree");
    let held = f.held("team", "alice").await;
    let paths: Vec<&str> = held.iter().map(|(p, _, _)| p.as_str()).collect();
    assert_eq!(
        paths,
        vec!["rich.md", "the-split-out-part.md"],
        "both engrams are alice's own drafts: {held:?}"
    );
    assert!(
        f.reads("the-split-out-part", &account("bob"))
            .await
            .is_err(),
        "and nobody else has either of them"
    );
    let mirrored: Vec<String> = overlay_journal::journal_entries(&f.state, "team")
        .entries
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert_eq!(
        mirrored,
        vec!["rich.md".to_string(), "the-split-out-part.md".to_string()],
        "and both are mirrored"
    );
}

/// Catching up is catching up on YOUR work. An agent that has just written a
/// draft asks `recent_activity` and has to see it there; the row it shadows is
/// the team's answer, not this reader's, and a path this reader deleted is not
/// recent activity for them at all.
#[tokio::test]
async fn recent_activity_lists_the_readers_own_drafts_and_not_the_rows_they_shadow() {
    let f = review_fixture().await;
    std::fs::write(f.domain_root("team").join("notes.md"), NOTES).unwrap();
    f.engine.sync(None).await.unwrap();
    let alice = account("alice");
    let who = Some("claude-code/2.0-for-alice");

    // A draft over a base row, retitled; a draft at a path no file holds; and
    // a deletion of a second base row.
    let read_plan = f.engine.read_engram(&read("plan"), &alice).await.unwrap();
    f.engine
        .save_engram(
            &crystalline_service::params::SaveParams {
                domain: "team".to_string(),
                identifier: "plan".to_string(),
                content: PLAN.replace("title: Plan", "title: Alice's Plan"),
                expected_checksum: read_plan["checksum"].as_str().unwrap().to_string(),
            },
            &alice,
        )
        .await
        .unwrap();
    f.engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] a page only alice has #team"),
            who,
            &alice,
        )
        .await
        .unwrap();
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "notes".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            who,
            &alice,
        )
        .await
        .unwrap();

    let recent = |scope: Scope| {
        let engine = f.engine.clone();
        async move {
            let answer = engine
                .recent_activity(
                    &crystalline_service::params::RecentParams {
                        domains: vec!["team".to_string()],
                        // Wide enough to reach the base rows the fixture's
                        // files carry, which are dated rather than written now.
                        timeframe: Some("10y".to_string()),
                        types: Vec::new(),
                    },
                    &scope,
                )
                .await
                .unwrap();
            let titles: Vec<String> = answer["engrams"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["title"].as_str().unwrap_or_default().to_string())
                .collect();
            (answer, titles)
        }
    };

    let (mine, my_titles) = recent(alice.clone()).await;
    assert!(
        my_titles.contains(&"Alice's Plan".to_string()) && !my_titles.contains(&"Plan".to_string()),
        "her draft is the row, and the one it shadows is not beside it: {mine}"
    );
    assert!(
        my_titles.contains(&"Fresh".to_string()),
        "the page only she has is in her catch-up: {mine}"
    );
    assert!(
        !my_titles.contains(&"Notes".to_string()),
        "and the one she deleted is not: {mine}"
    );
    assert_eq!(
        mine["count"],
        serde_json::json!(my_titles.len()),
        "the count is the count of what came back: {mine}"
    );

    let (theirs, their_titles) = recent(account("bob")).await;
    assert!(
        their_titles.contains(&"Plan".to_string())
            && their_titles.contains(&"Notes".to_string())
            && !their_titles.contains(&"Alice's Plan".to_string())
            && !their_titles.contains(&"Fresh".to_string()),
        "everybody else catches up on what the team reviewed: {theirs}"
    );
}

/// A deletion is a deletion however the engram was addressed. An identifier
/// that names no domain resolves across base rows, and once one has resolved
/// the domain is known - so the reader's own tombstone over it is one lookup
/// away and is honoured.
///
/// The draft half stays conditional on naming a domain, and the test says so
/// rather than leaving a reader to find out: an engram that exists only as a
/// draft is reached by naming its domain.
#[tokio::test]
async fn a_tombstone_is_honoured_for_an_identifier_that_names_no_domain() {
    let f = review_fixture().await;
    let alice = account("alice");
    let bare = |identifier: &str| ReadParams {
        identifier: identifier.to_string(),
        domain: None,
        share_link: None,
        include_images: None,
    };

    assert!(
        f.engine.read_engram(&bare("plan"), &alice).await.is_ok(),
        "before the deletion she reads it unnamed like anybody else"
    );
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            Some("claude-code/2.0-for-alice"),
            &alice,
        )
        .await
        .unwrap();

    let miss = f
        .engine
        .read_engram(&bare("plan"), &alice)
        .await
        .expect_err("her deletion holds for an identifier that names no domain");
    assert!(
        miss.to_string().contains("no engram matches 'plan'"),
        "in the words a bare identifier nobody wrote produces: {miss}"
    );
    assert!(
        f.engine
            .read_engram(&bare("plan"), &account("bob"))
            .await
            .is_ok(),
        "and it is still there for everybody else"
    );
}

/// The other half of the same rule: a bare identifier resolving to a base row
/// this reader is drafting over reads the DRAFT'S text, not the base's, once
/// the domain is known.
///
/// `resolve_shadowed`'s bare-identifier branch returns `Ok((desc, source,
/// Some(actor)))` for this shape rather than falling through to the base
/// descriptor - only the tombstone half above had a test.
#[tokio::test]
async fn a_draft_shadows_a_base_row_for_an_identifier_that_names_no_domain() {
    let f = review_fixture().await;
    let alice = account("alice");
    let bare = |identifier: &str| ReadParams {
        identifier: identifier.to_string(),
        domain: None,
        share_link: None,
        include_images: None,
    };

    assert!(
        f.engine.read_engram(&bare("plan"), &alice).await.unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("the plan as the team has it"),
        "before her draft she reads the base row like anybody else"
    );

    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;

    let hers = f.engine.read_engram(&bare("plan"), &alice).await.unwrap();
    assert!(
        hers["content"]
            .as_str()
            .unwrap()
            .contains("the plan as alice would have it"),
        "her draft's text is read, not the base row's, once the domain is known: {hers}"
    );

    let theirs = f
        .engine
        .read_engram(&bare("plan"), &account("bob"))
        .await
        .unwrap();
    assert!(
        theirs["content"]
            .as_str()
            .unwrap()
            .contains("the plan as the team has it"),
        "and everybody else still reads the base row: {theirs}"
    );
}

/// **An authenticated search answers out of the caller's own drafts, and out of
/// nobody else's.**
///
/// Driven through the real transport rather than at the engine seam, because
/// the whole claim is about an identity: the account is resolved once at the
/// door, `overlay_actor` reads it off the scope that resolution produced, and
/// the store's actor screen reads that. Two accounts on one domain in review
/// mode is the shape that fails if any link in that chain answers with the
/// machine owner instead of the caller.
///
/// Three things are asserted for each of the two accounts, because a predicate
/// that got one of them wrong would still look right from the other two: the
/// caller's own draft is in the answer, the other caller's draft is not, and
/// the engram the team actually reviewed is in both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_authenticated_search_finds_the_callers_draft_and_nobody_elses() {
    let (f, addr, auth) = served_review_instance().await;
    // A base engram the team has, on the same topic as the drafts, so the
    // answer has something in it that is nobody's draft.
    std::fs::write(f.domain_root("team").join("ledger.md"), LEDGER).unwrap();
    f.engine.sync(None).await.unwrap();

    for who in ["alice", "bob"] {
        auth.add_user(who, who, None, Role::Editor, "pw1234567890")
            .await
            .unwrap();
    }
    let alice = crate::support::McpTestSession::open(
        &addr,
        Some(&auth.issue_mcp_token("alice", "t").await.unwrap().token),
    )
    .await;
    let bob = crate::support::McpTestSession::open(
        &addr,
        Some(&auth.issue_mcp_token("bob", "t").await.unwrap().token),
    )
    .await;

    // Each writes into the domain, and review mode routes each write into its
    // own author's draft.
    for (session, title, body) in [
        (
            &alice,
            "Ledger rota",
            "- [decision] alice takes the ledger rota next quarter #team",
        ),
        (
            &bob,
            "Ledger freeze",
            "- [decision] bob freezes the ledger before the audit #team",
        ),
    ] {
        let receipt = session
            .call_tool(
                "write_engram",
                serde_json::json!({
                    "domain": "team",
                    "title": title,
                    "content": body,
                }),
            )
            .await;
        // The receipt rides inside an SSE frame, so the JSON arrives escaped.
        assert!(
            receipt.contains(r#"\"draft\":true"#),
            "the write landed in a draft: {receipt}"
        );
    }

    let search = serde_json::json!({ "query": "ledger", "domains": ["team"] });
    let hers = alice.call_tool("search_engrams", search.clone()).await;
    assert!(
        hers.contains("ledger-rota"),
        "alice's search finds alice's draft: {hers}"
    );
    assert!(!hers.contains("ledger-freeze"), "and never bob's: {hers}");
    assert!(
        hers.contains("nightly-ledger"),
        "and the engram the team reviewed is still in it: {hers}"
    );

    let his = bob.call_tool("search_engrams", search).await;
    assert!(
        his.contains("ledger-freeze"),
        "bob's search finds bob's draft: {his}"
    );
    assert!(!his.contains("ledger-rota"), "and never alice's: {his}");
    assert!(
        his.contains("nightly-ledger"),
        "and the engram the team reviewed is in his answer too: {his}"
    );
}

/// **A draft never takes a permalink another path already holds.**
///
/// The overlay dimension relaxes what the index enforces: the unique index is
/// `(domain, permalink, actor)`, so a draft and a base row at a *different*
/// path can share one address and the database says nothing. Nothing
/// downstream can carry that state. A search merges its hits by permalink and
/// would drop one of the two without saying so, and a draft holding an address
/// the reviewed folder already spends could never be folded back into it,
/// since the base rows do refuse it there. So the write path keeps the rule
/// the import path keeps, in the words the import path uses.
///
/// Three verbs, because a permalink reaches a draft by three different routes:
/// a save takes it from the document verbatim, a create derives it from where
/// the engram lands, and a move carries the one the draft already has to a new
/// path. The move is the sharp one - it writes twice, so a refusal that came
/// too late would have vacated the source already, and a draft lives in its
/// row and nowhere else.
#[tokio::test]
async fn a_draft_never_takes_a_permalink_another_path_holds() {
    let f = review_fixture().await;
    let alice = account("alice");
    let who = Some("claude-code/2.0-for-alice");
    // Two more engrams the team reviewed: one whose path and permalink agree,
    // and one whose path and permalink do not, which is the shape a create can
    // collide with (its own address is always its path).
    std::fs::write(f.domain_root("team").join("notes.md"), NOTES).unwrap();
    std::fs::create_dir_all(f.domain_root("team").join("docs")).unwrap();
    std::fs::write(f.domain_root("team").join("docs").join("ledger.md"), LEDGER).unwrap();
    f.engine.sync(None).await.unwrap();

    // -- save: the document is written verbatim, so the permalink line in it is
    //    the address the row takes, and the path does not move --
    let read = f.engine.read_engram(&read("notes"), &alice).await.unwrap();
    let stolen = f
        .engine
        .save_engram(
            &crystalline_service::params::SaveParams {
                domain: "team".to_string(),
                identifier: "notes".to_string(),
                content: NOTES.replace("permalink: notes", "permalink: plan"),
                expected_checksum: read["checksum"].as_str().unwrap().to_string(),
            },
            &alice,
        )
        .await
        .expect_err("a save may not point her draft of one path at another path's address");
    assert!(
        stolen
            .to_string()
            .contains("permalink 'plan' already exists at another path")
            && stolen.to_string().contains("plan.md"),
        "and the refusal names the path that holds it: {stolen}"
    );
    assert!(
        f.held("team", "alice").await.is_empty(),
        "a refused save leaves her holding no draft at all"
    );

    // -- create: the address is where the engram lands, and an engram the team
    //    keeps somewhere else can already answer to it. `overwrite` is a
    //    same-path decision, so it is no way past this --
    let taken = f
        .engine
        .write_engram_as(
            &WriteParams {
                overwrite: true,
                ..write_params("team", "Nightly ledger", "- [idea] a second ledger #team")
            },
            who,
            &alice,
        )
        .await
        .expect_err("a create may not land on an address the team's folder already spends");
    assert_eq!(
        taken.to_string(),
        "permalink 'nightly-ledger' in domain 'team' belongs to 'docs/ledger.md' in folder 'docs', not in the domain root. An overwrite replaces an engram where it lives: move it with move_engram first, or change it in place with edit_engram",
        "naming where it is held, not just that it is"
    );

    // -- and the addresses stayed unique, which is what the refusals are for:
    //    a search answers with each one exactly once --
    let hits = f
        .engine
        .search_engrams(
            &crystalline_service::params::SearchParams {
                domains: vec!["team".to_string()],
                ..Default::default()
            },
            &alice,
        )
        .await
        .unwrap();
    let mut addresses: Vec<String> = hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["permalink"].as_str().unwrap_or_default().to_string())
        .collect();
    addresses.sort();
    let unique = {
        let mut seen = addresses.clone();
        seen.dedup();
        seen
    };
    assert_eq!(
        addresses, unique,
        "every address in her own search answers once: {addresses:?}"
    );
    assert!(
        addresses.contains(&"plan".to_string())
            && addresses.contains(&"nightly-ledger".to_string()),
        "both contested addresses are in it, each held by the engram the team reviewed: {addresses:?}"
    );

    // -- move: the draft carries its address to the new path, and the team can
    //    have taken that address in the meantime --
    f.engine
        .write_engram_as(
            &write_params("team", "Rota", "- [decision] alice takes the rota #team"),
            who,
            &alice,
        )
        .await
        .expect("nothing holds that address yet, so her draft may have it");
    std::fs::write(
        f.domain_root("team").join("other.md"),
        NOTES
            .replace("permalink: notes", "permalink: rota")
            .replace("Notes", "Rota"),
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();

    let moved = f
        .engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                // By path: the address itself now resolves to the engram the
                // team put at it, which is the collision seen from the other
                // side, and her draft answers to its own path whoever else
                // holds the address.
                identifier: "rota.md".to_string(),
                domain: "team".to_string(),
                destination: "archive/rota.md".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &alice,
        )
        .await
        .expect_err(
            "the team took that address while she was drafting, so the move has nowhere to land",
        );
    assert!(
        moved
            .to_string()
            .contains("permalink 'rota' already exists at another path")
            && moved.to_string().contains("other.md"),
        "naming the engram that now holds it: {moved}"
    );
    let held = f.held("team", "alice").await;
    let shape: Vec<(&str, bool)> = held
        .iter()
        .map(|(path, _, tomb)| (path.as_str(), *tomb))
        .collect();
    assert_eq!(
        shape,
        vec![("rota.md", false)],
        "and a move that cannot land writes nothing: her draft is where it was, not a tombstone \
         over a draft that is gone: {held:?}"
    );
}

// --- Task 6: the actor reaches the graph ------------------------------------

/// A draft's relation is in its author's own neighbourhood and in nobody
/// else's, seeded from either end.
///
/// The graph is where a leak is hardest to see and hardest to undo: an edge is
/// a fact about the engram at each of its ends, so a frontier that walked
/// somebody else's draft would tell a reader that a private page exists AND
/// pull the team's engrams into a neighbourhood through it. Seeded from both
/// ends because a screen applied at one endpoint only passes the test from the
/// side it screens.
#[tokio::test]
async fn a_drafts_relation_reaches_its_authors_context_and_nobody_elses() {
    let f = review_fixture().await;
    let alice = account("alice");
    let bob = account("bob");

    for (scope, title, body) in [
        (
            &alice,
            "Fresh",
            "- [idea] a page only alice has #team\n\n- relates_to [[Plan]]",
        ),
        (
            &bob,
            "Bobs idea",
            "- [idea] a page only bob has #team\n\n- relates_to [[Plan]]",
        ),
    ] {
        let receipt = f
            .engine
            .write_engram_as(&write_params("team", title, body), None, scope)
            .await
            .unwrap();
        assert_eq!(receipt["draft"], serde_json::json!(true), "{receipt}");
    }

    let context = async |anchor: &str, scope: &Scope| {
        f.engine
            .build_context(
                &crystalline_service::params::ContextParams {
                    anchor: anchor.to_string(),
                    depth: Some(1),
                    domains: Vec::new(),
                    timeframe: None,
                    max_related: None,
                },
                scope,
            )
            .await
    };
    /// The permalinks of a slice's nodes, sorted.
    fn nodes(value: &serde_json::Value) -> Vec<String> {
        let mut out: Vec<String> = value["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["permalink"].as_str().unwrap().to_string())
            .collect();
        out.sort();
        out
    }

    // Seeded at the base engram both drafts point at.
    assert_eq!(
        nodes(&context("crystalline://team/plan", &alice).await.unwrap()),
        vec!["fresh".to_string(), "plan".to_string()],
        "her own draft is in her neighbourhood of the plan, and his is not"
    );
    assert_eq!(
        nodes(&context("crystalline://team/plan", &bob).await.unwrap()),
        vec!["bobs-idea".to_string(), "plan".to_string()],
        "and his in his"
    );
    assert_eq!(
        nodes(
            &context("crystalline://team/plan", &account("carol"))
                .await
                .unwrap()
        ),
        vec!["plan".to_string()],
        "an account drafting nothing here sees the graph the team's files draw"
    );

    // Seeded at the draft itself, which only its author can anchor on at all.
    assert_eq!(
        nodes(&context("crystalline://team/fresh", &alice).await.unwrap()),
        vec!["fresh".to_string(), "plan".to_string()],
        "her draft is an anchor of her own"
    );
    assert!(
        context("crystalline://team/fresh", &bob).await.is_err(),
        "and for anybody else it is the miss an engram nobody wrote produces"
    );

    // A path its author deleted anchors nothing for them and is out of their
    // graph, while the team's neighbourhood is untouched.
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            None,
            &alice,
        )
        .await
        .unwrap();
    assert!(
        context("crystalline://team/plan", &alice).await.is_err(),
        "she deleted it, so there is nothing there to anchor on"
    );
    assert_eq!(
        nodes(&context("crystalline://team/fresh", &alice).await.unwrap()),
        vec!["fresh".to_string()],
        "and her draft stands alone, its relation reaching a path she took away"
    );
    assert_eq!(
        nodes(&context("crystalline://team/plan", &bob).await.unwrap()),
        vec!["bobs-idea".to_string(), "plan".to_string()],
        "her deletion is hers: the team's plan is where it was for everybody else"
    );
}

/// A draft's own relations are the ones its author reads back.
///
/// `read_engram` resolves a draft over a base row to the BASE descriptor, so
/// one engram keeps one address however it is being rewritten. The edges are
/// the other half of that answer and they are not the base row's: a relation
/// the draft added would read as unresolved and one it removed would still be
/// reported, which is the index contradicting the document in the same
/// response. Who points IN stays the base row's, because that is a fact about
/// the address the team shares rather than about the private rewrite.
///
/// The relation points at a base row, which is the only kind of target a
/// reference ever resolves to: a resolved edge is a fact about the domain, so
/// nothing lands on one reader's private draft.
#[tokio::test]
async fn a_drafts_own_relations_are_what_its_author_reads() {
    let f = review_fixture().await;
    let alice = account("alice");

    f.engine
        .edit_engram_as(
            &EditParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                operation: "append".to_string(),
                content: Some("- relates_to [[manifest]]".to_string()),
                key: None,
                value: None,
                values: None,
                find_text: None,
                expected_replacements: None,
                section: None,
                include_subsections: false,
                expected_checksum: None,
                ack_scope: None,
                share_link: None,
                model: None,
            },
            None,
            &alice,
        )
        .await
        .unwrap();

    let hers = f.engine.read_engram(&read("plan"), &alice).await.unwrap();
    assert_eq!(
        hers["permalink"],
        serde_json::json!("plan"),
        "one engram, one address: her read is still of the team's plan"
    );
    let relations = hers["relations"].as_array().unwrap();
    assert_eq!(
        relations.len(),
        1,
        "the relation she wrote is in the document she reads: {hers}"
    );
    assert_eq!(
        relations[0]["resolved"],
        serde_json::json!(true),
        "and it resolves, because her own row is where her edges hang: {hers}"
    );

    let theirs = f
        .engine
        .read_engram(&read("plan"), &account("bob"))
        .await
        .unwrap();
    assert!(
        theirs["relations"].as_array().unwrap().is_empty(),
        "and the engram the team reviewed has no relation at all: {theirs}"
    );
}

// --- Task 7: turning review mode on, and folding it off ---------------------

/// The confirm a test means when it names one actor's choice.
fn folds(pairs: &[(&str, FoldChoice)]) -> ReviewModeConfirm {
    ReviewModeConfirm::Confirmed {
        folds: pairs
            .iter()
            .map(|(actor, choice)| ((*actor).to_string(), *choice))
            .collect(),
    }
}

/// The permalinks one actor's plan entry names, with the conflict each carries.
fn plan_entries(plan: &serde_json::Value, actor: &str) -> Vec<(String, bool, bool)> {
    plan["actors"]
        .as_array()
        .expect("the plan lists actors")
        .iter()
        .find(|row| row["actor"] == serde_json::json!(actor))
        .map(|row| {
            row["drafts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| {
                    (
                        d["path"].as_str().unwrap().to_string(),
                        d["tombstone"].as_bool().unwrap(),
                        !d["conflict"].is_null(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The `review` key the config file on disk carries for a domain, as a string.
fn review_key(f: &Fixture, domain: &str) -> Option<String> {
    let text = std::fs::read_to_string(f.root.join("config.yaml")).unwrap();
    let cfg: GlobalConfig = serde_yaml_ng::from_str(&text).unwrap();
    cfg.domains
        .get(domain)
        .and_then(|e| e.review.as_ref())
        .map(|_| "overlay".to_string())
}

/// Review mode is a promise that every change is reviewed before it lands, and
/// a domain that already has unshared work in its folder cannot make it: the
/// work in the tree went round no review at all, and turning the mode on would
/// bless it silently. So the refusal names the paths and says what to do with
/// them.
#[tokio::test]
async fn enabling_review_on_a_dirty_domain_refuses_naming_the_paths() {
    let f = origin_fixture().await;
    std::fs::write(
        f.domain_root("team").join("notes.md"),
        PLAN.replace("permalink: plan", "permalink: notes")
            .replace("Plan", "Notes"),
    )
    .unwrap();

    let refused = f
        .engine
        .set_review_mode(
            "team",
            Some(ReviewMode::Overlay),
            ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .expect_err("a folder with unshared work in it cannot start reviewing");
    let words = refused.to_string();
    assert!(
        words.contains("has 1 unshared change in its folder")
            && words.contains("share or revert it first, then enable review"),
        "the refusal says what to do with them: {words}"
    );
    assert!(
        words.contains("notes.md"),
        "and names the path that is in the way: {words}"
    );
    assert_eq!(
        review_key(&f, "team"),
        None,
        "and the configuration was not written on the way to refusing"
    );
}

/// Two shapes a domain can be in that review mode has no answer for: a domain
/// with no GitHub origin, where a reviewed change has nowhere to be proposed,
/// and a virtual domain, whose engrams live in the database with no folder for
/// a fold to land in.
#[tokio::test]
async fn enabling_review_needs_an_origin_and_refuses_a_virtual_domain() {
    let f = fixture().await;

    let refused = f
        .engine
        .set_review_mode(
            "team",
            Some(ReviewMode::Overlay),
            ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .expect_err("a domain with nowhere to propose a change reviews nothing");
    assert!(
        refused.to_string().contains(
            "domain 'team' is not connected to GitHub, and review mode needs that to propose \
             changes: connect it to a GitHub repository first, then enable review"
        ),
        "the refusal names the missing half: {refused}"
    );

    f.engine.domain_add_virtual("scratch").await.unwrap();
    let refused = f
        .engine
        .set_review_mode(
            "scratch",
            Some(ReviewMode::Overlay),
            ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .expect_err("a virtual domain has no folder a fold could land in");
    assert!(
        refused.to_string().contains("virtual domain"),
        "the refusal says which kind of domain this is: {refused}"
    );
    assert_eq!(review_key(&f, "team"), None);
    assert_eq!(review_key(&f, "scratch"), None);
}

/// The clean case: the key lands in the config file AND the mode is live in
/// this engine straight away, which is the half a config write alone would not
/// prove.
#[tokio::test]
async fn enabling_review_on_a_clean_domain_writes_the_config() {
    let f = origin_fixture().await;
    let alice = account("alice");

    // Before: the domain takes changes directly, and alice's write is in the
    // folder the team shares.
    f.engine
        .write_engram_as(
            &write_params("team", "Direct", "- [fact] written before review #team"),
            None,
            &alice,
        )
        .await
        .unwrap();
    assert!(
        f.domain_root("team").join("direct.md").exists(),
        "a direct domain takes a write into its own folder"
    );
    f.snapshot_origin("team");

    let preview = f
        .engine
        .set_review_mode(
            "team",
            Some(ReviewMode::Overlay),
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(preview["applied"], serde_json::json!(false));
    assert_eq!(
        review_key(&f, "team"),
        None,
        "a preview answers the question and writes nothing"
    );

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            Some(ReviewMode::Overlay),
            ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(receipt["applied"], serde_json::json!(true));
    assert_eq!(receipt["review"], serde_json::json!("overlay"));
    assert_eq!(
        review_key(&f, "team"),
        Some("overlay".to_string()),
        "the configuration on disk says the domain reviews changes"
    );

    let now = f
        .engine
        .write_engram_as(
            &write_params("team", "Reviewed", "- [fact] written after review #team"),
            None,
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(
        now["draft"],
        serde_json::json!(true),
        "and the very next write joins her draft rather than the folder: {now}"
    );
    assert!(
        !f.domain_root("team").join("reviewed.md").exists(),
        "the folder still says what the team reviewed"
    );
}

/// Leaving review mode ends every actor's private drafts one way or the other,
/// so the plan is put before anybody answers: who holds what, which of their
/// drafts are deletions, and which paths more than one of them is drafting.
#[tokio::test]
async fn disable_preview_lists_every_actors_entries() {
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.tombstone("team", "bob", "plan.md").await;

    let plan = f
        .engine
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();

    assert_eq!(plan["applied"], serde_json::json!(false));
    assert_eq!(plan["domain"], serde_json::json!("team"));
    assert_eq!(plan["mode"], serde_json::json!("direct"));
    assert_eq!(
        plan["actors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (
                row["actor"].as_str().unwrap().to_string(),
                row["entries"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![("alice".to_string(), 2), ("bob".to_string(), 1)],
        "every actor holding anything is named, in order: {plan}"
    );
    assert_eq!(
        plan_entries(&plan, "alice"),
        vec![
            ("fresh.md".to_string(), false, false),
            ("plan.md".to_string(), false, false),
        ],
        "her drafts, by path, neither of them a deletion: {plan}"
    );
    assert_eq!(
        plan_entries(&plan, "bob"),
        vec![("plan.md".to_string(), true, false)],
        "and his one deletion says it is one: {plan}"
    );
    assert_eq!(
        plan["contested_paths"],
        serde_json::json!([{ "path": "plan.md", "actors": ["alice", "bob"] }]),
        "a path two of them are drafting is named before either is folded: {plan}"
    );

    assert_eq!(
        f.held("team", "alice").await.len(),
        2,
        "a preview changes nothing at all"
    );
    assert_eq!(review_key(&f, "team"), Some("overlay".to_string()));
}

/// A fold is the drafts landing in the folder the team shares: a rewrite
/// becomes the file, a new page becomes a new file, a deletion takes the file
/// away - and the overlay is empty afterwards, mirror included, so the next
/// sync has nothing to bring back.
#[tokio::test]
async fn a_confirmed_fold_lands_on_disk_and_empties_the_overlay() {
    let f = review_fixture().await;
    std::fs::write(
        f.domain_root("team").join("notes.md"),
        PLAN.replace("permalink: plan", "permalink: notes")
            .replace("Plan", "Notes"),
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();

    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "notes".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            None,
            &account("alice"),
        )
        .await
        .unwrap();

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(receipt["applied"], serde_json::json!(true));
    assert_eq!(
        receipt["folded"],
        serde_json::json!([{ "actor": "alice", "written": 2, "deleted": 1 }]),
        "the receipt says what landed and what went: {receipt}"
    );

    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("plan.md")).unwrap(),
        ALICE_DRAFT,
        "her rewrite is the file now"
    );
    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("fresh.md")).unwrap(),
        ALICE_NEW,
        "and the page only she had is a file the team has"
    );
    assert!(
        !f.domain_root("team").join("notes.md").exists(),
        "and the page she deleted is gone from the folder"
    );

    assert!(
        f.held("team", "alice").await.is_empty(),
        "nothing of hers is left in the overlay"
    );
    assert_eq!(
        review_key(&f, "team"),
        None,
        "and the domain takes changes directly again"
    );

    // The index followed the tree: her rewrite is what everybody reads, and the
    // engram she deleted is not there for anybody.
    let read = f.reads("plan", &account("bob")).await.unwrap();
    assert!(
        read.contains("alice would have it"),
        "the folded text is the team's plan now: {read}"
    );
    assert!(
        f.reads("notes", &account("bob")).await.is_err(),
        "and the engram she deleted is gone for everybody"
    );

    // The journal went with the rows. A second sync is what proves it: the
    // restore runs in every sync pass, so a mirror left behind would put the
    // drafts straight back.
    f.engine.sync(None).await.unwrap();
    assert!(
        f.held("team", "alice").await.is_empty(),
        "a sync after the fold brings nothing back"
    );
}

/// The file rows one actor's plan entry names, as `(path, tombstone)` pairs.
/// A file row is told apart from an engram row by its `kind`, which is the one
/// key an engram row does not carry.
fn plan_file_rows(plan: &serde_json::Value, actor: &str) -> Vec<(String, bool)> {
    plan["actors"]
        .as_array()
        .expect("the plan lists actors")
        .iter()
        .find(|row| row["actor"] == serde_json::json!(actor))
        .map(|row| {
            row["drafts"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|d| d["kind"] == serde_json::json!("file"))
                .map(|d| {
                    assert!(
                        d.get("permalink").is_none(),
                        "a file answers to no address, so it carries no permalink: {d}"
                    );
                    assert!(
                        d["conflict"].is_null(),
                        "and an address cannot be in its way: {d}"
                    );
                    (
                        d["path"].as_str().unwrap().to_string(),
                        d["tombstone"].as_bool().unwrap(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A file somebody drafted is a draft change like any other, so the plan counts
/// it and names it - and says which of the rows is a file, because what happens
/// to a file when it folds is not what happens to a page.
#[tokio::test]
async fn the_fold_plan_counts_a_file_as_an_entry_and_lists_it_as_kind_file() {
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.file("team", "alice", "assets/deck.png", DECK_PNG).await;

    let plan = f
        .engine
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        plan["actors"][0]["entries"],
        serde_json::json!(3),
        "two pages and one file are three draft changes: {plan}"
    );
    assert_eq!(
        plan_entries(&plan, "alice"),
        vec![
            ("fresh.md".to_string(), false, false),
            ("plan.md".to_string(), false, false),
            ("assets/deck.png".to_string(), false, false),
        ],
        "the engram rows are exactly what they were, and the file row is after \
         them: {plan}"
    );
    assert_eq!(
        plan_file_rows(&plan, "alice"),
        vec![("assets/deck.png".to_string(), false)],
        "and the file is the one row marked as one: {plan}"
    );
    for row in plan["actors"][0]["drafts"]
        .as_array()
        .unwrap()
        .iter()
        .take(2)
    {
        assert!(
            row.get("kind").is_none(),
            "an engram row keeps its exact shape, `kind` included by absence: {row}"
        );
        assert!(row["permalink"].is_string(), "{row}");
    }
}

/// A fold takes the files with the pages: a file somebody drafted becomes a
/// file the team has, a file they deleted goes, and both the bytes and the row
/// that describes them move together.
#[tokio::test]
async fn a_confirmed_fold_lands_the_files_and_applies_the_sidecars() {
    let f = review_fixture().await;
    std::fs::create_dir_all(f.domain_root("team").join("assets")).unwrap();
    std::fs::write(f.domain_root("team").join("assets/old.png"), OLD_PNG).unwrap();
    f.engine.sync(None).await.unwrap();
    assert_eq!(
        attachment_paths(&f).await,
        vec!["assets/old.png".to_string()],
        "the team's own file is the one the domain holds to start with"
    );

    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.file("team", "alice", "assets/deck.png", DECK_PNG).await;
    f.delete_file("team", "alice", "assets/old.png").await;

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        receipt["folded"],
        serde_json::json!([{ "actor": "alice", "written": 2, "deleted": 1 }]),
        "the page and the file both landed, and the deletion counts as one: {receipt}"
    );

    assert_eq!(
        std::fs::read(f.domain_root("team").join("assets/deck.png")).unwrap(),
        DECK_PNG,
        "her file is the team's file now, byte for byte"
    );
    assert!(
        !f.domain_root("team").join("assets/old.png").exists(),
        "and the one she deleted is gone from the folder"
    );
    assert_eq!(
        attachment_paths(&f).await,
        vec!["assets/deck.png".to_string()],
        "the rows followed the files, both ways"
    );
    assert!(
        f.files_held("team", "alice").is_empty(),
        "and nothing of hers is left in the files overlay"
    );
    assert!(
        !f.state.join("overlays/team/alice/files").exists(),
        "the folder itself went with them"
    );
}

/// **Leaving review mode with any actor's files unreadable refuses outright**,
/// whatever anybody answered, and nothing of anybody's is touched.
///
/// The sweep at the end of the fold is a walk of the tree, not of the plan. So
/// an unreadable listing that merely dropped an actor out of the plan left the
/// sweep removing every actor it could still count - which with no folding
/// actor at all is somebody's only copy of their work deleted after the plan
/// said there was nothing to decide. The decision is keyed off the listing
/// itself for that reason, and the plan reports the actor it could not read
/// rather than omitting them.
///
/// The unreadable state is a plain file where a directory belongs, not a
/// permission bit: it is portable, deterministic, and it binds for root too.
#[tokio::test]
async fn leaving_review_mode_with_an_unreadable_files_folder_refuses_and_keeps_every_actors_files()
{
    let f = review_fixture().await;
    f.file("team", "alice", "assets/deck.png", DECK_PNG).await;
    // Bob's files folder is not a folder. He holds no rows either, so nothing
    // but this listing could ever have named him.
    let bob = f.state.join("overlays/team/bob");
    std::fs::create_dir_all(&bob).unwrap();
    std::fs::write(bob.join("files"), "not a folder").unwrap();

    // The plan reports him rather than leaving him out, because an actor a plan
    // does not name is an actor nobody can answer for.
    let plan = f
        .engine
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let bobs = plan["actors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["actor"] == serde_json::json!("bob"))
        .cloned()
        .expect("the actor whose files could not be read is in the plan");
    assert_eq!(
        bobs["files_unreadable"],
        serde_json::json!(true),
        "and the plan says why there is nothing to decide about him: {plan}"
    );

    // Both shapes of answer refuse, and the one with no folding actor at all is
    // the one that used to destroy alice's work.
    for answer in [
        folds(&[]),
        folds(&[("alice", FoldChoice::Fold)]),
        folds(&[("alice", FoldChoice::Discard)]),
    ] {
        let refused = f
            .engine
            .set_review_mode("team", None, answer, &Scope::Unrestricted)
            .await
            .expect_err("a files overlay nobody can list is not one anybody can answer for");
        let text = refused.to_string();
        assert!(
            text.contains("bob") && text.contains("could not be read"),
            "the refusal names the actor and why: {text}"
        );
        assert_eq!(
            f.files_held("team", "alice"),
            vec![("assets/deck.png".to_string(), false)],
            "and her only copy of her work is where she put it"
        );
        assert!(
            bob.join("files").is_file(),
            "as is whatever is standing in his way"
        );
        assert_eq!(
            review_key(&f, "team"),
            Some("overlay".to_string()),
            "the domain reviews changes still, so the same call works later"
        );
    }

    // Readable again - he holds nothing, so nothing names him - and the same
    // call goes through.
    std::fs::remove_file(bob.join("files")).unwrap();
    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect("once the tree can be read, the answer can be carried out");
    assert_eq!(
        std::fs::read(f.domain_root("team").join("assets/deck.png")).unwrap(),
        DECK_PNG,
        "her file is the team's file now"
    );
}

/// An empty files folder is nothing to decide, so nobody is asked about it -
/// and it is still swept.
///
/// A folder with no entries in it can be left behind by a write that failed
/// after creating its parents. Listing the actor is what lets the sweep end it;
/// asking the person leaving review mode to fold or discard an actor who holds
/// nothing is a question with no content, and refusing a confirm that does not
/// answer it would make a domain that holds nothing impossible to take out of
/// review mode.
#[tokio::test]
async fn an_actor_with_an_empty_files_folder_is_asked_about_by_nobody_and_swept_anyway() {
    let f = review_fixture().await;
    let empty = f.state.join("overlays/team/alice/files");
    std::fs::create_dir_all(&empty).unwrap();

    let plan = f
        .engine
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        plan["actors"],
        serde_json::json!([]),
        "an actor holding nothing is nobody the plan has to name: {plan}"
    );

    let receipt = f
        .engine
        .set_review_mode("team", None, folds(&[]), &Scope::Unrestricted)
        .await
        .expect("an answer that names nobody is the whole answer here");
    assert_eq!(receipt["applied"], serde_json::json!(true), "{receipt}");
    assert!(
        !empty.exists(),
        "and the folder went with the mode, as an empty one should"
    );
}

/// A statement that a direct domain takes changes directly stays a statement,
/// whatever state the overlay tree is in.
///
/// `PUT {"mode":"direct"}` on a domain that already takes changes directly and
/// holds no drafts writes nothing, closes no room and syncs nothing - which is
/// the whole point of that branch. A damaged overlay tree is a fact about a
/// domain nobody can draft in, so it has no bearing on the answer: the refusal
/// that protects a fold applies where there is a fold to protect.
#[tokio::test]
async fn a_no_op_statement_on_a_direct_domain_succeeds_over_a_damaged_overlay_tree() {
    let f = fixture().await;
    std::fs::create_dir_all(f.state.join("overlays")).unwrap();
    std::fs::write(f.state.join("overlays/team"), "not a folder").unwrap();

    let receipt = f
        .engine
        .set_review_mode("team", None, folds(&[]), &Scope::Unrestricted)
        .await
        .expect("a domain that takes changes directly already is told so, not refused");
    assert_eq!(receipt["applied"], serde_json::json!(true), "{receipt}");
    assert_eq!(receipt["folded"], serde_json::json!([]), "{receipt}");
    assert_eq!(receipt["discarded"], serde_json::json!([]), "{receipt}");
}

/// **A fold that failed part way folds the leftover file on the next call.**
///
/// The review key comes off in the middle of the verb, so everything after it
/// has to work with the key already off: the second call reads the overlay
/// whatever the key says, folds what is left and only then sweeps. If that read
/// ever asked the key again, the fold would find no files, and the sweep - a
/// walk of the tree - would delete exactly the ones it had just been unable to
/// see.
#[tokio::test]
async fn a_fold_that_failed_part_way_folds_the_leftover_file_on_the_next_call() {
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.file("team", "alice", "assets/deck.png", DECK_PNG).await;
    // The folder's `assets` is not a folder, so the file half of the fold fails
    // where the page half has already landed. Deterministic and portable: no
    // permission bit is involved.
    std::fs::write(f.domain_root("team").join("assets"), "not a folder").unwrap();

    let failed = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect_err("the file could not be written into the folder");
    assert!(
        failed.to_string().contains("assets"),
        "the failure names the path it could not write: {failed}"
    );
    // The half-state the recovery starts from: the key is off, her page landed,
    // her rows are still there and her file is still hers.
    assert_eq!(review_key(&f, "team"), None);
    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("plan.md")).unwrap(),
        ALICE_DRAFT,
        "the page half of the fold landed before the file half failed"
    );
    assert_eq!(
        f.files_held("team", "alice"),
        vec![("assets/deck.png".to_string(), false)],
        "and her file is untouched in the overlay"
    );

    // The same call again, once the way is clear.
    std::fs::remove_file(f.domain_root("team").join("assets")).unwrap();
    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect("leaving review mode does not require the domain to be in it");

    assert_eq!(
        std::fs::read(f.domain_root("team").join("assets/deck.png")).unwrap(),
        DECK_PNG,
        "the leftover file folded on the repeat"
    );
    assert_eq!(
        attachment_paths(&f).await,
        vec!["assets/deck.png".to_string()],
        "with its row beside it"
    );
    assert!(
        f.files_held("team", "alice").is_empty(),
        "and the overlay is empty"
    );
}

/// One actor's fold is one actor's files, and nobody else's travel with them.
#[tokio::test]
async fn a_fold_carries_only_the_folding_actors_files() {
    let f = review_fixture().await;
    f.file("team", "alice", "assets/hers.png", DECK_PNG).await;
    f.file("team", "bob", "assets/his.png", OLD_PNG).await;

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold), ("bob", FoldChoice::Discard)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        receipt["folded"],
        serde_json::json!([{ "actor": "alice", "written": 1, "deleted": 0 }]),
        "one file folded, and it is hers: {receipt}"
    );
    assert_eq!(
        receipt["discarded"],
        serde_json::json!([{ "actor": "bob", "entries": 1 }]),
        "and his ended where it stood: {receipt}"
    );

    assert_eq!(
        attachment_paths(&f).await,
        vec!["assets/hers.png".to_string()],
        "the folder gained hers and nothing of his"
    );
    assert!(
        !f.domain_root("team").join("assets/his.png").exists(),
        "his bytes never reached the folder"
    );
    assert!(
        f.files_held("team", "alice").is_empty() && f.files_held("team", "bob").is_empty(),
        "and both overlays are empty, whichever answer each of them gave"
    );
}

/// A discard is the other answer for a file too: the bytes end with the
/// directory and the folder never hears about any of it.
#[tokio::test]
async fn a_discard_removes_the_files_folder_and_leaves_the_tree_alone() {
    let f = review_fixture().await;
    std::fs::create_dir_all(f.domain_root("team").join("assets")).unwrap();
    std::fs::write(f.domain_root("team").join("assets/old.png"), OLD_PNG).unwrap();
    f.engine.sync(None).await.unwrap();
    let before = f.tree("team");

    f.file("team", "alice", "assets/deck.png", DECK_PNG).await;
    f.delete_file("team", "alice", "assets/old.png").await;

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Discard)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        receipt["discarded"],
        serde_json::json!([{ "actor": "alice", "entries": 2 }]),
        "her file and her deletion are the two things that ended: {receipt}"
    );

    assert_eq!(
        f.tree("team"),
        before,
        "the folder is byte for byte as it was"
    );
    assert!(
        f.domain_root("team").join("assets/old.png").exists(),
        "the file she deleted in her draft is still the team's"
    );
    assert!(
        !f.domain_root("team").join("assets/deck.png").exists(),
        "and the one she added never became anybody's"
    );
    assert_eq!(
        attachment_paths(&f).await,
        vec!["assets/old.png".to_string()],
        "the rows say the same"
    );
    assert!(
        !f.state.join("overlays/team/alice/files").exists(),
        "her files overlay went with her drafts"
    );
}

/// A discard is the other answer: the drafts end and the folder never hears
/// about them.
#[tokio::test]
async fn a_discard_drops_without_touching_disk() {
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    let before = f.tree("team");

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Discard)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        receipt["discarded"],
        serde_json::json!([{ "actor": "alice", "entries": 2 }]),
        "the receipt says how much was dropped: {receipt}"
    );

    assert_eq!(
        f.tree("team"),
        before,
        "the folder is byte for byte as it was"
    );
    assert!(
        f.held("team", "alice").await.is_empty(),
        "and her rows are gone"
    );
    f.engine.sync(None).await.unwrap();
    assert!(
        f.held("team", "alice").await.is_empty(),
        "a sync after the discard brings nothing back either"
    );
}

// --- the local-changes feature: list, diff and discard ---------------------

/// The list a member reads of a reviewing domain is exactly their own drafts,
/// rows and files alike, and never the keeper's.
#[tokio::test]
async fn a_review_mode_change_list_names_exactly_the_callers_own_drafts() {
    let f = reviewed_origin_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.tombstone("team", "alice", "MANIFEST.md").await;
    f.file("team", "alice", "assets/logo.png", b"\x89PNG\r\n\x1a\n")
        .await;
    f.draft("team", "bob", "bob.md", ALICE_NEW).await;

    let mine = f
        .engine
        .local_changes("team", &ShareActor::Account("alice".to_string()))
        .await
        .unwrap();
    assert_eq!(mine["mode"], "review", "{mine}");
    let rows: Vec<(String, String)> = mine["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["path"].as_str().unwrap().to_string(),
                c["kind"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("MANIFEST.md".to_string(), "deleted".to_string()),
            ("assets/logo.png".to_string(), "added".to_string()),
            ("fresh.md".to_string(), "added".to_string()),
            ("plan.md".to_string(), "modified".to_string()),
        ],
        "{mine}"
    );
    let plan = &mine["changes"][3];
    assert_eq!(
        plan["sha"],
        crate::support::sha256_hex(ALICE_DRAFT.as_bytes()),
        "{plan}"
    );
    assert_eq!(plan["size_before"], PLAN.len(), "{plan}");
    assert_eq!(plan["size_after"], ALICE_DRAFT.len(), "{plan}");
    assert_eq!(plan["engram"]["permalink"], "plan");
    assert_eq!(
        mine["changes"][0]["sha"],
        serde_json::Value::Null,
        "a deletion has no current side"
    );
    assert_eq!(mine["changes"][1]["binary"], true, "{mine}");
    assert_eq!(mine["skipped_large"], serde_json::json!([]));
    assert!(
        !mine.to_string().contains("bob.md"),
        "never another actor's draft: {mine}"
    );

    let bobs = f
        .engine
        .local_changes("team", &ShareActor::Account("bob".to_string()))
        .await
        .unwrap();
    assert_eq!(bobs["changes"].as_array().unwrap().len(), 1, "{bobs}");
    assert_eq!(bobs["changes"][0]["path"], "bob.md");

    let detail = f
        .engine
        .local_change(
            "team",
            "plan.md",
            &ShareActor::Account("alice".to_string()),
            Some(1024 * 1024),
        )
        .await
        .unwrap();
    assert_eq!(
        detail["base"], PLAN,
        "the folder's copy is the base side: {detail}"
    );
    assert_eq!(detail["current"], ALICE_DRAFT);
    assert_eq!(detail["too_large"], false);
}

/// A discard clears one draft and leaves the other, ends the cleared draft's
/// grants, refuses a stale digest and a draft somebody has open, and never
/// moves a byte of the folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_mode_discard_clears_exactly_the_named_drafts() {
    let f = reviewed_origin_fixture().await;
    let sessions = CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.draft(
        "team",
        "alice",
        "open.md",
        ALICE_NEW
            .replace("permalink: fresh", "permalink: open")
            .as_str(),
    )
    .await;
    f.file("team", "alice", "assets/logo.png", b"png").await;
    let before = f.tree("team");
    assert!(
        f.domain_root("team").join("index.md").is_file(),
        "the listing the discard below names is a file that is really there"
    );
    let _joined = sessions.join("team", "open", Some("alice")).await.unwrap();
    let alice = ShareActor::Account("alice".to_string());

    let report = f
        .engine
        .discard_local_changes(
            "team",
            &[
                DiscardTarget {
                    path: "plan.md".to_string(),
                    sha256: Some(crate::support::sha256_hex(ALICE_DRAFT.as_bytes())),
                },
                DiscardTarget {
                    path: "fresh.md".to_string(),
                    sha256: Some("0".repeat(64)),
                },
                DiscardTarget {
                    path: "open.md".to_string(),
                    sha256: None,
                },
                DiscardTarget {
                    path: "assets/logo.png".to_string(),
                    sha256: Some(crate::support::sha256_hex(b"png")),
                },
                DiscardTarget {
                    path: "nowhere.md".to_string(),
                    sha256: None,
                },
                DiscardTarget {
                    path: "index.md".to_string(),
                    sha256: None,
                },
            ],
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(
        report["cleared"],
        serde_json::json!([
            { "path": "plan.md", "kind": "modified" },
            { "path": "assets/logo.png", "kind": "added" },
        ]),
        "{report}"
    );
    assert_eq!(
        report["refused"],
        serde_json::json!([
            { "path": "fresh.md", "reason": "changed_since" },
            { "path": "open.md", "reason": "open_in_editor" },
            { "path": "nowhere.md", "reason": "unknown_path" },
            { "path": "index.md", "reason": "unknown_path" },
        ]),
        "the folder's own listing is refused by name: {report}"
    );
    assert_eq!(report["restored"], serde_json::json!([]));
    assert_eq!(report["deleted"], serde_json::json!([]));
    assert_eq!(report["reindexed"], 0);

    let held: Vec<String> = f
        .held("team", "alice")
        .await
        .into_iter()
        .map(|(p, _, _)| p)
        .collect();
    assert_eq!(
        held,
        vec!["fresh.md".to_string(), "open.md".to_string()],
        "one cleared, two left"
    );
    assert!(
        !attachment_paths(&f)
            .await
            .contains(&"assets/logo.png".to_string()),
        "her draft file went with it"
    );
    assert_eq!(
        f.tree("team"),
        before,
        "the folder is byte for byte as it was"
    );
    // The cleared path is nobody's draft any more, so the reader's own view
    // of it is the base again.
    let read = f
        .engine
        .read_engram(&read("plan"), &scope_of("alice"))
        .await
        .unwrap();
    assert!(read.get("draft").is_none(), "{read}");
}

/// A discard that puts back a MANIFEST saying `reflection: on` (the folder's
/// copy said off) moves the Reflection's mode through a targeted pass over
/// that one file: the pages under `reflections/` leave the engram index and
/// get their page rows at once, without a sync.
#[tokio::test]
async fn a_discard_that_puts_the_reflection_switch_back_makes_the_reflection_whole() {
    let f = origin_fixture().await;
    let root = f.domain_root("team");
    let on = MANIFEST.replace("status: stable\n", "status: stable\nreflection: on\n");
    std::fs::write(root.join("MANIFEST.md"), &on).unwrap();
    std::fs::create_dir_all(root.join("reflections")).unwrap();
    let page = "# B\n\nFor people.\n\n## Part\n<!-- r:aaaa1111 -->\n\nText.\n";
    std::fs::write(root.join("reflections/b.md"), page).unwrap();
    f.engine.sync(None).await.unwrap();
    f.snapshot_origin("team");
    for rel in ["MANIFEST.md", "plan.md", "reflections/b.md"] {
        crystalline_remote::state::write_base_file(
            &f.origins.join("team"),
            rel,
            &std::fs::read(root.join(rel)).unwrap(),
        )
        .unwrap();
    }
    // Switched off by hand and synced: the page is an engram now.
    std::fs::write(root.join("MANIFEST.md"), MANIFEST).unwrap();
    f.engine.sync(None).await.unwrap();
    let rows = |f: &Fixture| {
        let store = f.store.clone();
        async move {
            let store = store.lock().await;
            let id = store.domain_id("team").await.unwrap().unwrap();
            let engrams: Vec<String> = store.file_stamps(id).await.unwrap().into_keys().collect();
            let pages: Vec<String> = store
                .list_reflection_stamps(id)
                .await
                .unwrap()
                .into_iter()
                .map(|s| s.path)
                .collect();
            (engrams, pages)
        }
    };
    let (engrams, pages) = rows(&f).await;
    assert!(
        engrams.contains(&"reflections/b.md".to_string()),
        "{engrams:?}"
    );
    assert!(pages.is_empty(), "{pages:?}");

    let report = f
        .engine
        .discard_local_changes(
            "team",
            &[DiscardTarget {
                path: "MANIFEST.md".to_string(),
                sha256: None,
            }],
            &ShareActor::Owner,
        )
        .await
        .unwrap();
    assert_eq!(
        report["restored"],
        serde_json::json!(["MANIFEST.md"]),
        "{report}"
    );
    let (engrams, pages) = rows(&f).await;
    assert!(
        !engrams.iter().any(|p| p.starts_with("reflections/")),
        "{engrams:?}"
    );
    assert_eq!(pages, vec!["b.md"]);
}

/// A team domain lists the working tree against its base, diffs one path and
/// puts it back, re-indexing exactly what moved.
#[tokio::test]
async fn a_team_domain_lists_diffs_and_discards_its_local_changes() {
    let f = origin_fixture().await;
    let root = f.domain_root("team");
    // This domain shares its folder listings, so its own `index.md` is a file
    // detection looks at rather than one it never sees. That is what makes the
    // refusal below a fact about the name: the listing is there, it differs
    // from the base as soon as `fresh.md` lands beside it, and it is still
    // named by no list and discardable by nobody.
    std::fs::write(
        root.join("MANIFEST.md"),
        MANIFEST.replace(
            "status: stable\n",
            "status: stable\ngenerated_indexes: shared\n",
        ),
    )
    .unwrap();
    assert!(
        root.join("index.md").is_file(),
        "the fixture's own sync generated the listing"
    );
    f.snapshot_origin("team");
    // The base tree a first pull writes, beside the stamps the fixture wrote.
    for rel in ["MANIFEST.md", "plan.md", "index.md"] {
        crystalline_remote::state::write_base_file(
            &f.origins.join("team"),
            rel,
            &std::fs::read(root.join(rel)).unwrap(),
        )
        .unwrap();
    }
    std::fs::write(root.join("plan.md"), ALICE_DRAFT).unwrap();
    std::fs::write(root.join("fresh.md"), ALICE_NEW).unwrap();
    f.engine.sync(None).await.unwrap();
    assert!(
        std::fs::read_to_string(root.join("index.md"))
            .unwrap()
            .contains("Fresh"),
        "the listing itself moved when the new engram landed, so detection sees it too"
    );
    let owner = ShareActor::Owner;

    let list = f.engine.local_changes("team", &owner).await.unwrap();
    assert_eq!(list["mode"], "team");
    let paths: Vec<&str> = list["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        vec!["fresh.md", "plan.md"],
        "the refreshed listing is never named: {list}"
    );
    assert_eq!(list["changes"][1]["kind"], "modified");
    assert_eq!(list["changes"][1]["size_before"], PLAN.len());

    let detail = f
        .engine
        .local_change("team", "plan.md", &owner, Some(4))
        .await
        .unwrap();
    assert_eq!(
        detail["too_large"], true,
        "a four-byte cap withholds both texts: {detail}"
    );
    assert!(detail["base"].is_null() && detail["current"].is_null());
    let detail = f
        .engine
        .local_change("team", "plan.md", &owner, None)
        .await
        .unwrap();
    assert_eq!(detail["base"], PLAN);
    assert_eq!(detail["current"], ALICE_DRAFT);
    let missing = f
        .engine
        .local_change("team", "nowhere.md", &owner, None)
        .await
        .unwrap_err();
    assert!(
        missing
            .to_string()
            .contains("not among this domain's unshared changes"),
        "{missing}"
    );

    let report = f
        .engine
        .discard_local_changes(
            "team",
            &[
                DiscardTarget {
                    path: "plan.md".to_string(),
                    sha256: Some(crate::support::sha256_hex(ALICE_DRAFT.as_bytes())),
                },
                DiscardTarget {
                    path: "fresh.md".to_string(),
                    sha256: Some("0".repeat(64)),
                },
                DiscardTarget {
                    path: "index.md".to_string(),
                    sha256: None,
                },
            ],
            &owner,
        )
        .await
        .unwrap();
    assert_eq!(
        report["restored"],
        serde_json::json!(["plan.md"]),
        "{report}"
    );
    assert_eq!(
        report["refused"],
        serde_json::json!([
            { "path": "fresh.md", "reason": "changed_since" },
            { "path": "index.md", "reason": "unknown_path" },
        ]),
        "a listing is refused by name while the batch beside it proceeds: {report}"
    );
    assert_eq!(report["reindexed"], 1);
    assert_eq!(std::fs::read_to_string(root.join("plan.md")).unwrap(), PLAN);
    assert!(root.join("fresh.md").exists());
    // The index followed the file: the team's line is back, alice's is gone.
    let read = f
        .engine
        .read_engram(&read("plan"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("as the team has it"),
        "{read}"
    );
    assert!(
        read.get("local_change").is_none(),
        "matches the base again: {read}"
    );

    // A target that names no digest discards what the list shows now, which is
    // what an agent calling without `expected` means (spec J1).
    let report = f
        .engine
        .discard_local_changes(
            "team",
            &[DiscardTarget {
                path: "fresh.md".to_string(),
                sha256: None,
            }],
            &owner,
        )
        .await
        .unwrap();
    assert_eq!(
        report["deleted"],
        serde_json::json!(["fresh.md"]),
        "{report}"
    );
    assert!(
        !root.join("fresh.md").exists(),
        "the page only alice had is gone"
    );
}

/// The diff block is built from one detection walk however many files differ,
/// and every entry in it says exactly what asking for that one path says.
///
/// A walk reads and hashes every file of the domain, so a block built by
/// asking per path cost one walk per changed file. That is invisible in the
/// answer, which is byte for byte the same either way, so this test counts the
/// walks as well as comparing the two forms.
#[tokio::test]
async fn a_diff_block_walks_the_domain_once_and_matches_the_single_path_form() {
    let f = origin_fixture().await;
    let root = f.domain_root("team");
    f.snapshot_origin("team");
    // The base tree a first pull writes, beside the stamps the fixture wrote.
    for rel in ["MANIFEST.md", "plan.md", "index.md"] {
        if !root.join(rel).is_file() {
            continue;
        }
        crystalline_remote::state::write_base_file(
            &f.origins.join("team"),
            rel,
            &std::fs::read(root.join(rel)).unwrap(),
        )
        .unwrap();
    }
    let second = ALICE_NEW
        .replace("title: Fresh", "title: Second")
        .replace("permalink: fresh", "permalink: second")
        .replace("# Fresh", "# Second");
    std::fs::write(root.join("plan.md"), ALICE_DRAFT).unwrap();
    std::fs::write(root.join("fresh.md"), ALICE_NEW).unwrap();
    std::fs::write(root.join("second.md"), &second).unwrap();
    f.engine.sync(None).await.unwrap();

    let before = f.engine.detection_walks();
    let status = f
        .engine
        .origin_status(Some("team"), true, true, &Scope::Unrestricted)
        .await
        .unwrap();
    let walks = f.engine.detection_walks() - before;
    let diff = status["domains"][0]["detail"]["diff"]
        .as_array()
        .unwrap()
        .clone();
    let paths: Vec<&str> = diff.iter().map(|d| d["path"].as_str().unwrap()).collect();
    assert_eq!(
        paths,
        vec!["fresh.md", "plan.md", "second.md"],
        "three files differ: {status}"
    );
    assert_eq!(
        walks, 1,
        "three changed files and one walk for the whole block: {status}"
    );

    for entry in &diff {
        let path = entry["path"].as_str().unwrap();
        let one = f
            .engine
            .local_change("team", path, &ShareActor::Owner, None)
            .await
            .unwrap();
        assert_eq!(
            *entry, one,
            "the block's entry for {path} is the detail of that path"
        );
    }
}

/// The detail payload says how a team page differs from the base, and says
/// nothing on a direct domain or in review mode.
#[tokio::test]
async fn the_detail_payload_carries_local_change_for_a_team_page_only() {
    let f = origin_fixture().await;
    let root = f.domain_root("team");
    let plain = f
        .engine
        .read_engram(&read("plan"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(
        plain.get("local_change").is_none(),
        "matches the base: {plain}"
    );
    // The base copy a first pull leaves behind, which is what the discard
    // below restores from.
    f.snapshot_origin("team");
    for rel in ["MANIFEST.md", "plan.md"] {
        crystalline_remote::state::write_base_file(
            &f.origins.join("team"),
            rel,
            &std::fs::read(root.join(rel)).unwrap(),
        )
        .unwrap();
    }
    std::fs::write(root.join("plan.md"), ALICE_DRAFT).unwrap();
    std::fs::write(root.join("fresh.md"), ALICE_NEW).unwrap();
    f.engine.sync(None).await.unwrap();
    let edited = f
        .engine
        .read_engram(&read("plan"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(edited["local_change"], "modified", "{edited}");
    let added = f
        .engine
        .read_engram(&read("fresh"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(added["local_change"], "added", "{added}");

    // The page's Discard posts the checksum the page was read at, and the
    // engine guards the discard with the digest the change list reports. The
    // two are the same string or the page's Discard is refused as
    // `changed_since` every single time, so the equality is asserted here
    // rather than left to hold by accident.
    let list = f
        .engine
        .local_changes("team", &ShareActor::Owner)
        .await
        .unwrap();
    let listed = list["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["path"] == serde_json::json!("plan.md"))
        .unwrap_or_else(|| panic!("the edited page is a change: {list}"));
    assert_eq!(
        listed["sha"], edited["checksum"],
        "the page's checksum is the digest the discard is guarded by: {list}"
    );
    let report = f
        .engine
        .discard_local_changes(
            "team",
            &[DiscardTarget {
                path: "plan.md".to_string(),
                sha256: Some(edited["checksum"].as_str().unwrap().to_string()),
            }],
            &ShareActor::Owner,
        )
        .await
        .unwrap();
    assert_eq!(
        report["restored"],
        serde_json::json!(["plan.md"]),
        "the digest the page posts is the one the guard accepts: {report}"
    );
    assert_eq!(std::fs::read_to_string(root.join("plan.md")).unwrap(), PLAN);

    let r = reviewed_origin_fixture().await;
    r.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    let draft = r
        .engine
        .read_engram(&read("plan"), &scope_of("alice"))
        .await
        .unwrap();
    assert_eq!(draft["draft"], true);
    assert!(
        draft.get("local_change").is_none(),
        "a reviewing domain says draft instead: {draft}"
    );
}

/// Leaving review mode decides the fate of somebody's unshared work, so it is
/// never decided by omission: a confirm that does not say what to do with an
/// actor's drafts refuses and names them.
#[tokio::test]
async fn a_confirm_missing_an_actor_refuses() {
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "bob", "fresh.md", ALICE_NEW).await;
    let before = f.tree("team");

    let refused = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect_err("bob's drafts were not spoken for");
    assert!(
        refused.to_string().contains("bob"),
        "the refusal names who is unaccounted for: {refused}"
    );

    let refused = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[
                ("alice", FoldChoice::Fold),
                ("bob", FoldChoice::Discard),
                ("carol", FoldChoice::Fold),
            ]),
            &Scope::Unrestricted,
        )
        .await
        .expect_err("carol holds nothing here, so naming her is a mistake worth saying");
    assert!(
        refused.to_string().contains("carol"),
        "the refusal names the actor who holds nothing: {refused}"
    );

    assert_eq!(f.tree("team"), before, "neither refusal touched the folder");
    assert_eq!(f.held("team", "alice").await.len(), 1);
    assert_eq!(f.held("team", "bob").await.len(), 1);
    assert_eq!(review_key(&f, "team"), Some("overlay".to_string()));
}

/// One engram answers to one address, and a fold is where two of them can meet:
/// two actors folding the same path, and a draft whose address the team took
/// while it was being drafted. Both refuse before anything is written, and the
/// preview flags the second one ahead of the confirm.
#[tokio::test]
async fn a_fold_that_would_collide_refuses_and_the_preview_flags_it() {
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "bob", "plan.md", ALICE_DRAFT).await;
    let before = f.tree("team");

    let refused = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold), ("bob", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect_err("two folds cannot both be the file at one path");
    assert!(
        refused.to_string().contains("plan.md")
            && refused.to_string().contains("alice")
            && refused.to_string().contains("bob"),
        "the refusal names the path and both actors: {refused}"
    );
    assert_eq!(f.tree("team"), before, "and nothing was written on the way");

    // One of them folding and the other discarding is not a collision at all.
    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold), ("bob", FoldChoice::Discard)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("plan.md")).unwrap(),
        ALICE_DRAFT
    );

    // The second shape: the team takes an address while somebody is drafting
    // under it. Nothing converges that today, so the fold is where it is caught.
    let g = review_fixture().await;
    let alice = account("alice");
    g.engine
        .write_engram_as(
            &write_params("team", "Rota", "- [decision] alice takes the rota #team"),
            None,
            &alice,
        )
        .await
        .unwrap();
    std::fs::write(
        g.domain_root("team").join("other.md"),
        PLAN.replace("permalink: plan", "permalink: rota")
            .replace("Plan", "Rota"),
    )
    .unwrap();
    g.engine.sync(None).await.unwrap();

    let plan = g
        .engine
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        plan_entries(&plan, "alice"),
        vec![("rota.md".to_string(), false, true)],
        "the preview flags the draft that cannot land: {plan}"
    );

    let refused = g
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect_err("the address is spoken for, so her draft has nowhere to land");
    assert!(
        refused.to_string().contains("rota.md")
            && refused.to_string().contains("alice")
            && refused.to_string().contains("other.md"),
        "the refusal names her path, her name and the engram that holds the address: {refused}"
    );
    assert_eq!(
        g.held("team", "alice").await.len(),
        1,
        "and her draft is still hers to fix"
    );
}

/// A fold writes the files of a domain somebody may be co-editing right now, so
/// the rooms are closed first: a room closed afterwards would land its own
/// stale text over the fold and the drafts would be gone with nothing to redo
/// them from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fold_closes_open_rooms_first() {
    let f = review_fixture().await;
    let sessions = crystalline_service::collab::session::CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;

    // A room over a path in the same domain, with text in it that has never
    // been saved. Not the path being folded: there the fold and the room's
    // final save both write the same file and the last one wins whichever
    // order they run in, which says nothing about the order. Here the room's
    // save is its own change to the tree, and the question the assertion asks
    // is whether the sync at the end of the fold saw it.
    let joined = sessions.join("team", "plan", None).await.unwrap();
    let doc = Doc::with_options(yrs::Options {
        offset_kind: yrs::OffsetKind::Utf16,
        ..yrs::Options::default()
    });
    let replies = joined
        .session
        .handle_frame(
            joined.conn,
            &Message::Sync(SyncMessage::SyncStep1(doc.transact().state_vector())).encode_v1(),
        )
        .await;
    for reply in replies {
        let mut decoder = DecoderV1::from(reply.as_slice());
        for message in MessageReader::new(&mut decoder).flatten() {
            if let Message::Sync(SyncMessage::SyncStep2(update)) = message {
                doc.transact_mut()
                    .apply_update(Update::decode_v1(&update).unwrap())
                    .unwrap();
            }
        }
    }
    let update = {
        let text = doc.get_or_insert_text("content");
        let mut txn = doc.transact_mut();
        let end = text.len(&txn);
        text.insert(&mut txn, end, "typed but never flushed\n");
        txn.encode_update_v1()
    };
    joined
        .session
        .handle_frame(
            joined.conn,
            &Message::Sync(SyncMessage::Update(update)).encode_v1(),
        )
        .await;
    assert_eq!(sessions.session_count().await, 1, "the room is open");

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        receipt["rooms_closed"],
        serde_json::json!(1),
        "the room was swept: {receipt}"
    );
    assert_eq!(sessions.session_count().await, 0, "and it is not there now");
    assert!(
        std::fs::read_to_string(f.domain_root("team").join("plan.md"))
            .unwrap()
            .contains("typed but never flushed"),
        "the room's final save landed in the folder the domain keeps"
    );
    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("fresh.md")).unwrap(),
        ALICE_NEW,
        "and the fold landed beside it"
    );
    let read = f.reads("plan", &account("bob")).await.unwrap();
    assert!(
        read.contains("typed but never flushed"),
        "and the sync at the end of the fold saw both, because the room was \
         closed before it ran rather than after: {read}"
    );
    assert!(
        f.held("team", "owner").await.is_empty(),
        "and the room's save is in the file rather than in a draft nobody \
         planned for: the key comes off before the sweep, so the room's view \
         falls back to the folder - one step earlier and this save would have \
         made a draft row the plan never covered"
    );
}

/// The same sweep, of a room over one actor's OWN draft: the owner component
/// of a room's key must not hide it from the fold that ends every draft in the
/// domain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fold_sweeps_the_rooms_over_its_drafts_too() {
    let f = review_fixture().await;
    let sessions = crystalline_service::collab::session::CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    let joined = sessions
        .join("team", "fresh", Some("alice"))
        .await
        .expect("her draft is a document a room can be over");
    assert_eq!(sessions.session_count().await, 1);

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        receipt["rooms_closed"],
        serde_json::json!(1),
        "a room over her draft is one of the domain's rooms: {receipt}"
    );
    assert_eq!(sessions.session_count().await, 0);
    assert!(joined.session.is_disposed());
    assert!(
        f.held("team", "alice").await.is_empty(),
        "her rows went with the fold, room or no room"
    );
    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("fresh.md")).unwrap(),
        ALICE_NEW,
        "and what she drafted is what the folder holds"
    );
}

/// In review mode every legitimate write joins a draft, so anything the working
/// tree has that the origin does not got there some other way. It is reported
/// rather than blocked - the folder is the operator's - and a domain that is
/// not reviewing says nothing at all, because for it a local change is
/// ordinary unshared work.
#[tokio::test]
async fn a_review_domain_reports_its_out_of_band_tree_edits() {
    let f = reviewed_origin_fixture().await;

    // A reviewing domain says so with an empty list before it has anything to
    // name: the key's presence is what tells a client which mode this domain is
    // in, so an absent key on a clean folder would read as "takes changes
    // directly" rather than as "nothing has gone round review".
    let status = f
        .engine
        .origin_status(Some("team"), false, false, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(
        status["domains"][0]["out_of_band"],
        serde_json::json!([]),
        "a reviewing domain with a clean folder says so rather than saying nothing: {status}"
    );

    std::fs::write(
        f.domain_root("team").join("smuggled.md"),
        PLAN.replace("permalink: plan", "permalink: smuggled")
            .replace("Plan", "Smuggled"),
    )
    .unwrap();

    let status = f
        .engine
        .origin_status(Some("team"), false, false, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(
        status["domains"][0]["out_of_band"],
        serde_json::json!(["smuggled.md"]),
        "a reviewed domain names what appeared in its folder without review: {status}"
    );

    let g = origin_fixture().await;
    std::fs::write(
        g.domain_root("team").join("ordinary.md"),
        PLAN.replace("permalink: plan", "permalink: ordinary")
            .replace("Plan", "Ordinary"),
    )
    .unwrap();
    let status = g
        .engine
        .origin_status(Some("team"), false, false, &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(
        status["domains"][0].get("out_of_band").is_none(),
        "and a domain taking changes directly says nothing about out-of-band work: {status}"
    );
}

/// The plan and the fold answer one question, so the ordinary rename previews
/// the way it folds.
///
/// A rename inside an overlay is a PAIR: a tombstone at the old path and an
/// entry at the new one carrying the same address (`move_within_overlay`, and
/// Task 4's deviation 3 says why it has to be that shape). A preview that asked
/// only "does a base row hold this address" would call every rename a
/// collision, in red, on the one flow an author is most likely to have used -
/// and then fold it without complaint.
#[tokio::test]
async fn a_rename_inside_one_overlay_previews_clean_and_folds_clean() {
    let f = review_fixture().await;
    let alice = account("alice");

    f.engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                destination: "archive/plan.md".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &alice,
        )
        .await
        .unwrap();

    let plan = f
        .engine
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        plan_entries(&plan, "alice"),
        vec![
            ("archive/plan.md".to_string(), false, false),
            ("plan.md".to_string(), true, false),
        ],
        "her own deletion of the old path is what frees the address for the new one: {plan}"
    );

    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect("and the fold agrees with the plan that showed no conflict");
    assert!(
        !f.domain_root("team").join("plan.md").exists(),
        "the engram moved: the old path is gone"
    );
    assert!(
        f.domain_root("team").join("archive/plan.md").exists(),
        "and the new one is the file"
    );
}

/// A draft move at `destination` for one account, as the tests below ask it.
fn draft_move(identifier: &str, destination: &str) -> crystalline_service::params::MoveParams {
    crystalline_service::params::MoveParams {
        identifier: identifier.to_string(),
        domain: "team".to_string(),
        destination: destination.to_string(),
        destination_domain: None,
        permalink: None,
        update_links: None,
    }
}

/// The names one actor's journal folder holds at `sub`, as the disk spells them.
fn mirror_names(f: &Fixture, sub: &str) -> Vec<String> {
    let dir = f.root.join("state/overlays/team/alice").join(sub);
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// **A draft moved to another spelling of its own name finishes.** Where the
/// disk folds case, the two mirror paths are two strings but one lock, and
/// asking for that lock twice would wait for ever, holding the process's one
/// move at a time while it waited. Each case stands behind a timeout so a hang
/// is a failure rather than a stuck run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_case_only_move_of_a_draft_finishes() {
    let alice = account("alice");
    let in_time = std::time::Duration::from_secs(5);

    // Her own draft, lower case to upper.
    let f = review_fixture().await;
    f.engine
        .write_engram_as(&write_params("team", "Note", "her body"), None, &alice)
        .await
        .unwrap();
    tokio::time::timeout(
        in_time,
        f.engine.move_engram(&draft_move("note", "Note.md"), &alice),
    )
    .await
    .expect("note.md -> Note.md hung")
    .unwrap();
    assert!(mirror_names(&f, "").contains(&"Note.md".to_string()));
    assert!(f.reads("note", &alice).await.unwrap().contains("her body"));

    // Her draft of the team's file, upper case to lower.
    let f = review_fixture().await;
    std::fs::write(
        f.domain_root("team").join("Note.md"),
        "---\ntitle: Note\ntype: note\nstatus: draft\npermalink: note\n---\n\nteam body\n",
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    let mut over = write_params("team", "Note", "her body");
    over.overwrite = true;
    f.engine.write_engram_as(&over, None, &alice).await.unwrap();
    tokio::time::timeout(
        in_time,
        f.engine.move_engram(&draft_move("note", "note.md"), &alice),
    )
    .await
    .expect("Note.md -> note.md hung")
    .unwrap();
    assert!(mirror_names(&f, "").contains(&"note.md".to_string()));
    assert!(f.reads("note", &alice).await.unwrap().contains("her body"));

    // Only the folder's case differs.
    let f = review_fixture().await;
    let mut filed = write_params("team", "Note", "her body");
    filed.folder = Some("notes".to_string());
    f.engine
        .write_engram_as(&filed, None, &alice)
        .await
        .unwrap();
    tokio::time::timeout(
        in_time,
        f.engine
            .move_engram(&draft_move("notes/note", "Notes/note.md"), &alice),
    )
    .await
    .expect("notes/note.md -> Notes/note.md hung")
    .unwrap();
    let moved = f.reads("notes/note", &alice).await.unwrap();
    assert!(moved.contains("her body"), "{moved}");
}

/// **A draft move holds both draft locks, the lower key first.** Every other
/// writer of a draft takes the same two locks one at a time, so a move has to
/// wait for either and must not hold the second while it waits for the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_move_takes_both_draft_locks_lower_key_first() {
    let alice = account("alice");
    let f = review_fixture().await;
    f.engine
        .write_engram_as(&write_params("team", "Alpha", "body"), None, &alice)
        .await
        .unwrap();
    let mirror = |name: &str| f.root.join("state/overlays/team/alice").join(name);
    let low = f.engine.file_write_lock(&mirror("alpha.md"));
    let high = f.engine.file_write_lock(&mirror("zeta.md"));
    let settle = std::time::Duration::from_millis(300);
    let start = |destination: &'static str| {
        let (engine, alice) = (f.engine.clone(), alice.clone());
        tokio::spawn(async move {
            engine
                .move_engram(&draft_move("alpha", destination), &alice)
                .await
                .map(|_| ())
        })
    };

    // The lower key held elsewhere: the move waits, holding neither.
    let held = low.lock().await;
    let mut moving = start("zeta.md");
    assert!(
        tokio::time::timeout(settle, &mut moving).await.is_err(),
        "the move waits for the source's lock"
    );
    assert!(
        high.try_lock().is_ok(),
        "and does not hold the higher key while it waits for the lower"
    );
    drop(held);
    moving.await.unwrap().unwrap();
    assert!(mirror("zeta.md").is_file());

    // Back again, with the higher key held elsewhere: the move has taken the
    // lower one and waits for the higher, whichever end the source is.
    let held = high.lock().await;
    let mut moving = start("alpha.md");
    assert!(
        tokio::time::timeout(settle, &mut moving).await.is_err(),
        "the move waits for the source's lock"
    );
    // A slow machine takes longer to get there, so this asks until it has.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while low.try_lock().is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "the move holds the lower key, the destination this time, while it waits"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    drop(held);
    moving.await.unwrap().unwrap();
    assert!(mirror("alpha.md").is_file());
}

/// A team file at `from` that alice has moved to another spelling of its name,
/// with a draft of her own over it first when `draft` is set.
async fn team_file_moved_by_case(from: &str, to: &str, draft: bool) -> Fixture {
    let alice = account("alice");
    let f = review_fixture().await;
    std::fs::write(
        f.domain_root("team").join(from),
        "---\ntitle: Note\ntype: note\nstatus: draft\npermalink: note\n---\n\nteam body\n",
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    if draft {
        let mut over = write_params("team", "Note", "her body");
        over.overwrite = true;
        f.engine.write_engram_as(&over, None, &alice).await.unwrap();
    }
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        f.engine.move_engram(&draft_move("note", to), &alice),
    )
    .await
    .expect("the move hung")
    .unwrap();
    f
}

/// Every spelling of `note.md` the folder holds, with its last line.
fn notes_on_disk(f: &Fixture) -> Vec<(String, String)> {
    std::fs::read_dir(f.domain_root("team"))
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_name().to_string_lossy().to_lowercase() == "note.md")
        .map(|e| {
            let text = std::fs::read_to_string(e.path()).unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                text.lines().last().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// The four shapes of a case-only move of a team file: up and down, with and
/// without a draft over it, and the text each should end up with.
const CASE_MOVES: [(&str, &str, bool, &str); 4] = [
    ("Note.md", "note.md", false, "team body"),
    ("Note.md", "note.md", true, "her body"),
    ("note.md", "Note.md", false, "team body"),
    ("note.md", "Note.md", true, "her body"),
];

/// **A case-only move of a team file folds to one file, in the new spelling,
/// with its text.** The tombstone and the draft are one file on a disk that
/// folds case, so a deletion taken after the write would remove the draft, and
/// the team's file with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_case_only_move_of_a_team_file_folds_to_the_new_spelling() {
    for (from, to, draft, body) in CASE_MOVES {
        let f = team_file_moved_by_case(from, to, draft).await;
        f.engine
            .set_review_mode(
                "team",
                None,
                folds(&[("alice", FoldChoice::Fold)]),
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        assert_eq!(
            notes_on_disk(&f),
            vec![(to.to_string(), body.to_string())],
            "{from} -> {to}, draft {draft}"
        );
    }
}

/// This fixture's engine again over an empty index, as after a `reindex --wipe`:
/// only the journal can bring the drafts back.
async fn rebuilt_index(f: &Fixture) -> Arc<Engine> {
    let config_path = f.root.join("config.yaml");
    let config: GlobalConfig = crystalline_core::config::load_yaml(&config_path).unwrap();
    let store: Arc<StoreLock<dyn Store>> =
        Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
    let rebuilt = Arc::new(
        Engine::new(store, config, None, Some(config_path))
            .with_state_dir(f.state.clone())
            .with_origins_dir(f.origins.clone()),
    );
    rebuilt.sync(None).await.unwrap();
    rebuilt
}

/// **A case-only move of a team file survives a rebuild of the index.** The
/// journal is the only copy of the move, and it holds the tombstone beside the
/// draft, so the rows come back as they were: the new spelling answers, with
/// the draft's text, and the fold is not refused as a second engram at one
/// address.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_case_only_move_of_a_team_file_survives_a_rebuild() {
    let alice = account("alice");
    for (from, to, draft, body) in CASE_MOVES {
        let f = team_file_moved_by_case(from, to, draft).await;
        let mut journal: Vec<(String, bool)> =
            crystalline_service::overlay_journal::journal_entries(&f.state, "team")
                .entries
                .into_iter()
                .map(|entry| (entry.path, entry.content.is_none()))
                .collect();
        journal.sort();
        let mut wanted = vec![(from.to_string(), true), (to.to_string(), false)];
        wanted.sort();
        assert_eq!(journal, wanted, "{from} -> {to}, draft {draft}");

        let rebuilt = rebuilt_index(&f).await;

        let read_back = rebuilt.read_engram(&read("note"), &alice).await.unwrap();
        assert_eq!(read_back["path"], to, "{from} -> {to}, draft {draft}");
        assert!(
            read_back["content"].as_str().unwrap().contains(body),
            "{read_back}"
        );
        rebuilt
            .set_review_mode(
                "team",
                None,
                folds(&[("alice", FoldChoice::Fold)]),
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        assert_eq!(
            notes_on_disk(&f),
            vec![(to.to_string(), body.to_string())],
            "{from} -> {to}, draft {draft}"
        );
    }
}

/// **Sharing a case-only move does not delete the team's file, then or later.**
///
/// Detection folds case on every platform, so the spelling does not travel: a
/// share with a new text changes the team's file at the spelling the team has,
/// a share with no new text has nothing to carry, and the receipt says so.
///
/// What must not happen is a deletion. On a disk that folds case the first
/// share's convergence finds the draft equal to the base, and the tombstone
/// that was half of the same move has to end with it. Left behind it would hide
/// the file from its author and be shared as a deletion by their next share.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sharing_a_case_only_move_keeps_the_teams_file() {
    let alice = account("alice");
    let share = |f: &Fixture| {
        let engine = f.engine.clone();
        async move {
            engine
                .origin_share(
                    "team",
                    None,
                    None,
                    None,
                    None,
                    ShareActor::Account("alice".to_string()),
                )
                .await
                .unwrap()
        }
    };
    let names_the_move = |receipt: &serde_json::Value| {
        assert_eq!(
            receipt["spelling_not_shared"],
            serde_json::json!([{ "from": "plan.md", "to": "Plan.md" }]),
            "{receipt}"
        );
    };

    let f = reviewed_direct_origin_fixture().await;
    f.engine
        .move_engram(&draft_move("plan", "Plan.md"), &alice)
        .await
        .unwrap();
    let plan = f
        .engine
        .origin_share_preview(
            "team",
            None,
            None,
            None,
            ShareActor::Account("alice".to_string()),
            crystalline_service::engine::PreviewCredential::ActingIdentity,
        )
        .await
        .unwrap();
    assert!(plan["spelling_note"].is_string(), "{plan}");
    let receipt = share(&f).await;
    assert_eq!(receipt["outcome"], "nothing_to_share", "{receipt}");
    names_the_move(&receipt);
    assert_eq!(
        receipt["spelling_note"],
        "A share does not carry a change of letter case. The team's file keeps its name, and \
         any new text lands there."
    );
    assert!(f.domain_root("team").join("plan.md").is_file());

    let f = reviewed_direct_origin_fixture().await;
    let mut over = write_params("team", "Plan", "her body");
    over.overwrite = true;
    f.engine.write_engram_as(&over, None, &alice).await.unwrap();
    f.engine
        .move_engram(&draft_move("plan", "Plan.md"), &alice)
        .await
        .unwrap();
    let receipt = share(&f).await;
    assert_eq!(receipt["outcome"], "committed", "{receipt}");
    assert_eq!(receipt["deleted"], serde_json::json!([]), "{receipt}");
    names_the_move(&receipt);
    let on_disk = || std::fs::read_to_string(f.domain_root("team").join("plan.md")).unwrap();
    assert!(on_disk().contains("her body"), "{}", on_disk());

    // She can still read it, and sharing again finds nothing to do.
    let read_back = f.reads("plan", &alice).await.unwrap();
    assert!(read_back.contains("her body"), "{read_back}");
    let again = share(&f).await;
    assert_eq!(again["outcome"], "nothing_to_share", "{again}");
    assert!(on_disk().contains("her body"), "{}", on_disk());
}

/// **A move racing the first draft of its own source does not wait on itself.**
///
/// A writer holds the lock of a mirror that does not exist yet while the move
/// works out its two locks, then makes the mirror and lets go. Where the disk
/// folds case the destination's spelling now resolves to the source's mirror,
/// so a move that looks its locks up again would ask for one it already holds.
/// A move that has not reached its locks when the mirror appears sees one lock
/// from the start and passes too, so being late never fails this.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_racing_the_first_draft_of_its_source_finishes() {
    let alice = account("alice");
    let f = review_fixture().await;
    let team_file =
        "---\ntitle: Note\ntype: note\nstatus: draft\npermalink: note\n---\n\nteam body\n";
    std::fs::write(f.domain_root("team").join("Note.md"), team_file).unwrap();
    f.engine.sync(None).await.unwrap();

    let mirror = f.root.join("state/overlays/team/alice/Note.md");
    let lock = f.engine.file_write_lock(&mirror);
    let held = lock.lock().await;
    let (engine, who) = (f.engine.clone(), alice.clone());
    let moving = tokio::spawn(async move {
        engine
            .move_engram(&draft_move("note", "note.md"), &who)
            .await
            .map(|_| ())
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    std::fs::create_dir_all(mirror.parent().unwrap()).unwrap();
    std::fs::write(&mirror, team_file).unwrap();
    drop(held);

    tokio::time::timeout(std::time::Duration::from_secs(10), moving)
        .await
        .expect("the move waited on a lock it already held")
        .unwrap()
        .unwrap();
    let read_back = f.reads("note", &alice).await.unwrap();
    assert!(read_back.contains("team body"), "{read_back}");
}

/// **A fold keeps path order, so a failed write costs an ordinary rename no
/// file.** Only a tombstone that folds onto a draft of the same actor has to go
/// first. Here the new path sorts first, the write fails, and the old file is
/// still there for everybody until the same call is made again.
#[tokio::test]
async fn a_fold_that_cannot_write_a_rename_leaves_the_old_file_for_the_retry() {
    let alice = account("alice");
    let f = review_fixture().await;
    let root = f.domain_root("team");
    std::fs::write(
        root.join("zz.md"),
        "---\ntitle: Zz\ntype: note\nstatus: draft\npermalink: zz\n---\n\nteam body\n",
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    f.engine
        .move_engram(&draft_move("zz", "sub/zz.md"), &alice)
        .await
        .unwrap();

    // A file where the destination's folder has to go.
    std::fs::write(root.join("sub"), "in the way").unwrap();
    let fold = || {
        f.engine.set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
    };
    fold().await.expect_err("the destination cannot be written");
    assert!(root.join("zz.md").is_file(), "the old file is still there");

    std::fs::remove_file(root.join("sub")).unwrap();
    fold().await.unwrap();
    assert!(root.join("sub/zz.md").is_file());
    assert!(!root.join("zz.md").exists());
}

/// **A draft may not move onto another spelling of somebody else's file.** No
/// macOS or Windows checkout can hold the two (`E009`), and on such a disk the
/// fold would write over the team's file with no warning. Its own other spelling
/// is the one exception, since that is a rename of itself.
#[tokio::test]
async fn a_draft_move_onto_another_spelling_of_a_team_file_is_refused() {
    let alice = account("alice");
    let f = review_fixture().await;
    for (name, body) in [("a", "a body"), ("b", "b body")] {
        std::fs::write(
            f.domain_root("team").join(format!("{name}.md")),
            format!(
                "---\ntitle: {name}\ntype: note\nstatus: draft\npermalink: {name}\n---\n\n{body}\n"
            ),
        )
        .unwrap();
    }
    f.engine.sync(None).await.unwrap();
    let refused = f
        .engine
        .move_engram(&draft_move("a", "B.md"), &alice)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, crystalline_service::EngineError::Conflict(_)),
        "{refused}"
    );
    assert!(refused.to_string().contains("b.md"), "{refused}");

    // The same against a draft of her own that only she holds.
    f.engine
        .write_engram_as(&write_params("team", "Fresh", "body"), None, &alice)
        .await
        .unwrap();
    let refused = f
        .engine
        .move_engram(&draft_move("a", "FRESH.md"), &alice)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, crystalline_service::EngineError::Conflict(_)),
        "{refused}"
    );

    // Its own other spelling is a rename, not a collision.
    f.engine
        .move_engram(&draft_move("a", "A.md"), &alice)
        .await
        .unwrap();
}

/// **Discarding the deletion half of a folder-only case move keeps her text.**
///
/// On a disk that folds case `notes/x.md` and `Notes/x.md` are one mirror file,
/// which holds her draft while the deletion has a row and no sidecar. Ending the
/// deletion's row must not take that file away: it is the only copy a rebuild
/// can bring her text back from. Runs on either kind of disk, since a
/// case-sensitive one keeps two mirrors and must keep the draft too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn discarding_the_deletion_of_a_folder_case_move_keeps_her_text() {
    let alice = account("alice");
    let f = reviewed_origin_fixture().await;
    let dir = f.domain_root("team").join("notes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("x.md"),
        "---\ntitle: X\ntype: note\nstatus: draft\npermalink: notes/x\n---\n\nteam body\n",
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    let mut edit = write_params("team", "X", "her body");
    edit.folder = Some("notes".to_string());
    edit.overwrite = true;
    f.engine.write_engram_as(&edit, None, &alice).await.unwrap();
    f.engine
        .move_engram(&draft_move("notes/x", "Notes/x.md"), &alice)
        .await
        .unwrap();

    f.engine
        .discard_local_changes(
            "team",
            &[DiscardTarget {
                path: "notes/x.md".to_string(),
                sha256: None,
            }],
            &ShareActor::Account("alice".to_string()),
        )
        .await
        .unwrap();
    let mirrored = crystalline_service::overlay_journal::journal_entries(&f.state, "team").entries;
    assert!(
        mirrored.iter().any(|entry| entry
            .content
            .as_deref()
            .is_some_and(|t| t.contains("her body"))),
        "the journal still holds her text: {mirrored:?}"
    );
    let rebuilt = rebuilt_index(&f).await;
    let plan = rebuilt
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(plan_entries(&plan, "alice").len(), 1, "{plan}");
    // Where the disk folds case the mirror answers at the team's spelling, so
    // the address reads her draft. On a disk that keeps them apart the draft
    // stays at `Notes/x.md` and the address is still the team's file.
    if f.root.join("TEAM").exists() {
        let held = rebuilt.read_engram(&read("notes/x"), &alice).await.unwrap();
        assert!(
            held["content"].as_str().unwrap().contains("her body"),
            "{held}"
        );
    }
}

/// **A delete by address after that discard keeps her text too.** The address
/// answers with the team's file, whose path is the file her draft is mirrored in
/// on a disk that folds case, so the deletion must not take that file away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delete_by_address_after_that_discard_keeps_her_text() {
    let alice = account("alice");
    let f = reviewed_origin_fixture().await;
    let dir = f.domain_root("team").join("notes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("x.md"),
        "---\ntitle: X\ntype: note\nstatus: draft\npermalink: notes/x\n---\n\nteam body\n",
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    let mut edit = write_params("team", "X", "her body");
    edit.folder = Some("notes".to_string());
    edit.overwrite = true;
    f.engine.write_engram_as(&edit, None, &alice).await.unwrap();
    f.engine
        .move_engram(&draft_move("notes/x", "Notes/x.md"), &alice)
        .await
        .unwrap();
    f.engine
        .discard_local_changes(
            "team",
            &[DiscardTarget {
                path: "notes/x.md".to_string(),
                sha256: None,
            }],
            &ShareActor::Account("alice".to_string()),
        )
        .await
        .unwrap();
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "notes/x".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            None,
            &alice,
        )
        .await
        .unwrap();

    let mirrored = crystalline_service::overlay_journal::journal_entries(&f.state, "team").entries;
    assert!(
        mirrored.iter().any(|entry| entry
            .content
            .as_deref()
            .is_some_and(|t| t.contains("her body"))),
        "the journal still holds her text: {mirrored:?}"
    );
}

/// **A symlinked MANIFEST does not hide what the disk does.** The question is
/// asked of the folder the two files would land in, and it is not fooled by what
/// kind of entry stands there.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_spellings_are_judged_by_their_folder_with_a_symlinked_manifest() {
    let (alice, bob) = (account("alice"), account("bob"));
    let f = review_fixture().await;
    let root = f.domain_root("team");
    std::fs::rename(root.join("MANIFEST.md"), f.root.join("real-manifest.md")).unwrap();
    std::os::unix::fs::symlink(f.root.join("real-manifest.md"), root.join("MANIFEST.md")).unwrap();
    std::fs::write(
        root.join("a.md"),
        "---\ntitle: A\ntype: note\nstatus: draft\npermalink: a\n---\n\na body\n",
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    f.engine
        .move_engram(&draft_move("a", "Zed.md"), &alice)
        .await
        .unwrap();
    f.engine
        .write_engram_as(&write_params("team", "Zed", "bob body"), None, &bob)
        .await
        .unwrap();
    let folded = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold), ("bob", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await;
    if f.root.join("TEAM").exists() {
        folded.expect_err("one file cannot hold both");
        assert!(root.join("a.md").is_file(), "nothing was folded");
    } else {
        folded.unwrap();
        assert!(root.join("Zed.md").is_file() && root.join("zed.md").is_file());
    }
}

/// **Two people folding two spellings of one new path do not silently lose one
/// text.** On a disk that folds case those are one file, so the fold refuses as
/// it does for two people on one exact path, and nothing is written. On a disk
/// that keeps them apart they are two files, and both land.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_people_folding_two_spellings_of_one_path() {
    let (alice, bob) = (account("alice"), account("bob"));
    let f = review_fixture().await;
    let root = f.domain_root("team");
    std::fs::write(
        root.join("a.md"),
        "---\ntitle: A\ntype: note\nstatus: draft\npermalink: a\n---\n\na body\n",
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    f.engine
        .move_engram(&draft_move("a", "Zed.md"), &alice)
        .await
        .unwrap();
    f.engine
        .write_engram_as(&write_params("team", "Zed", "bob body"), None, &bob)
        .await
        .unwrap();

    let both = folds(&[("alice", FoldChoice::Fold), ("bob", FoldChoice::Fold)]);
    let folded = f
        .engine
        .set_review_mode("team", None, both, &Scope::Unrestricted)
        .await;
    if f.root.join("TEAM").exists() {
        let refusal = folded.expect_err("one file cannot hold both").to_string();
        assert!(
            refusal.contains("Zed.md") && refusal.contains("zed.md"),
            "{refusal}"
        );
        assert!(
            refusal.contains("alice") && refusal.contains("bob"),
            "{refusal}"
        );
        assert!(root.join("a.md").is_file(), "nothing was folded");
        assert!(!root.join("zed.md").exists(), "nothing was folded");

        // One of them folding on their own is no conflict.
        f.engine
            .set_review_mode(
                "team",
                None,
                folds(&[("alice", FoldChoice::Fold), ("bob", FoldChoice::Discard)]),
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        let text = std::fs::read_to_string(root.join("Zed.md")).unwrap();
        assert!(text.contains("a body"), "{text}");
    } else {
        folded.unwrap();
        let (upper, lower) = (
            std::fs::read_to_string(root.join("Zed.md")).unwrap(),
            std::fs::read_to_string(root.join("zed.md")).unwrap(),
        );
        assert!(upper.contains("a body"), "{upper}");
        assert!(lower.contains("bob body"), "{lower}");
    }
}

/// **A case move can be changed again, or undone, and her edit stays.** The other
/// spelling is the team's file she moved herself, so there is nothing in the way:
/// the draft moves to a third spelling or back, with no discard that would cost
/// her text, and it survives a rebuild and lands in the fold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_case_move_of_her_own_file_can_move_again_and_back() {
    let alice = account("alice");
    let f = team_file_moved_by_case("note.md", "Note.md", true).await;
    let holds_her_text = |f: &Fixture| {
        crystalline_service::overlay_journal::journal_entries(&f.state, "team")
            .entries
            .iter()
            .any(|entry| {
                entry
                    .content
                    .as_deref()
                    .is_some_and(|t| t.contains("her body"))
            })
    };

    f.engine
        .move_engram(&draft_move("note", "NOTE.md"), &alice)
        .await
        .unwrap();
    assert!(f.reads("note", &alice).await.unwrap().contains("her body"));
    assert!(holds_her_text(&f));

    f.engine
        .move_engram(&draft_move("note", "note.md"), &alice)
        .await
        .unwrap();
    assert!(f.reads("note", &alice).await.unwrap().contains("her body"));
    assert!(holds_her_text(&f));

    let rebuilt = rebuilt_index(&f).await;
    let read_back = rebuilt.read_engram(&read("note"), &alice).await.unwrap();
    assert_eq!(read_back["path"], "note.md", "{read_back}");
    assert!(
        read_back["content"].as_str().unwrap().contains("her body"),
        "{read_back}"
    );
    rebuilt
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        notes_on_disk(&f),
        vec![("note.md".to_string(), "her body".to_string())]
    );
}

/// **Two real files are not a move of one.** Where the disk keeps them apart,
/// deleting `note.md` and moving `Note.md` onto it would write over a file she
/// did not move, so that is still refused. Says so and returns where case folds.
#[tokio::test]
async fn a_move_onto_a_deleted_real_file_is_still_refused() {
    let alice = account("alice");
    let f = review_fixture().await;
    if f.root.join("TEAM").exists() {
        eprintln!("skipped: {} folds case", f.root.display());
        return;
    }
    for (name, address) in [("Note.md", "upper"), ("note.md", "lower")] {
        std::fs::write(
            f.domain_root("team").join(name),
            format!("---\ntitle: {address}\ntype: note\nstatus: draft\npermalink: {address}\n---\n\nbody\n"),
        )
        .unwrap();
    }
    f.engine.sync(None).await.unwrap();
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "lower".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            None,
            &alice,
        )
        .await
        .unwrap();
    f.engine
        .move_engram(&draft_move("upper", "note.md"), &alice)
        .await
        .unwrap_err();
}

/// **A different file with another spelling gets the plain refusal.**
#[tokio::test]
async fn a_refused_case_move_names_the_other_file() {
    let alice = account("alice");
    let f = review_fixture().await;
    for name in ["a", "b"] {
        std::fs::write(
            f.domain_root("team").join(format!("{name}.md")),
            format!(
                "---\ntitle: {name}\ntype: note\nstatus: draft\npermalink: {name}\n---\n\nbody\n"
            ),
        )
        .unwrap();
    }
    f.engine.sync(None).await.unwrap();
    let other = f
        .engine
        .move_engram(&draft_move("a", "B.md"), &alice)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        other,
        "'B.md' differs only in letter case from 'b.md', which is already an engram \
         in domain 'team'. macOS and Windows cannot hold the two, so pick another name."
    );
}

/// One address claimed at two paths by two people is a collision the plan has
/// to name, because neither draft is in the folder for the other one's
/// `conflict` to find and neither path is contested.
#[tokio::test]
async fn one_address_claimed_at_two_paths_is_flagged_in_the_plan_and_refused() {
    let f = review_fixture().await;
    // Written straight into the store, because the write path lets this state
    // happen and no verb produces it in one call: the permalink rule screens a
    // draft against the base rows and against its OWN author's drafts, never
    // against somebody else's, so alice may point alpha.md at 'shared' and bob
    // may point beta.md at the same address a moment later.
    let alpha = ALICE_NEW
        .replace("permalink: fresh", "permalink: shared")
        .replace("Fresh", "Alpha");
    let beta = ALICE_NEW
        .replace("permalink: fresh", "permalink: shared")
        .replace("Fresh", "Beta");
    f.draft("team", "alice", "alpha.md", &alpha).await;
    f.draft("team", "bob", "beta.md", &beta).await;
    let before = f.tree("team");

    let plan = f
        .engine
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Preview,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        plan["contested_addresses"],
        serde_json::json!([{
            "permalink": "shared",
            "paths": ["alpha.md", "beta.md"],
            "actors": ["alice", "bob"],
        }]),
        "the plan names the address before either of them answers: {plan}"
    );

    let refused = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold), ("bob", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect_err("one engram answers to one address, so both cannot land");
    let words = refused.to_string();
    assert!(
        words.contains("shared") && words.contains("alpha.md") && words.contains("beta.md"),
        "the refusal names the address and both paths: {words}"
    );
    assert_eq!(f.tree("team"), before, "and nothing was written on the way");
    assert_eq!(review_key(&f, "team"), Some("overlay".to_string()));

    // One of them folding is no collision at all.
    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold), ("bob", FoldChoice::Discard)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(f.domain_root("team").join("alpha.md").exists());
    assert!(!f.domain_root("team").join("beta.md").exists());
}

/// The rooms are swept before the folds, so what they save is part of the
/// folder the folds have to fit into - and the check that decides whether they
/// fit has to be asked of the folder as it stands THEN.
///
/// A room whose author edited the frontmatter's permalink line moves a base
/// engram's address. If the fold validated against the folder as it was before
/// the sweep, it would write a second engram at that address and the first
/// thing to notice would be the sync at the end - by which time the key is off,
/// the files are written and every actor's rows have been dropped, with the
/// domain's sync failing the same way for ever after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_room_that_takes_an_address_while_it_closes_refuses_with_nothing_folded() {
    let f = review_fixture().await;
    let sessions = crystalline_service::collab::session::CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    // Her draft answers to 'fresh', which nothing in the folder holds yet.
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;

    let joined = sessions.join("team", "plan", None).await.unwrap();
    let doc = Doc::with_options(yrs::Options {
        offset_kind: yrs::OffsetKind::Utf16,
        ..yrs::Options::default()
    });
    let replies = joined
        .session
        .handle_frame(
            joined.conn,
            &Message::Sync(SyncMessage::SyncStep1(doc.transact().state_vector())).encode_v1(),
        )
        .await;
    for reply in replies {
        let mut decoder = DecoderV1::from(reply.as_slice());
        for message in MessageReader::new(&mut decoder).flatten() {
            if let Message::Sync(SyncMessage::SyncStep2(update)) = message {
                doc.transact_mut()
                    .apply_update(Update::decode_v1(&update).unwrap())
                    .unwrap();
            }
        }
    }
    // The one edit that moves an address: the frontmatter's permalink line,
    // retyped onto the address her draft already answers to.
    let update = {
        let text = doc.get_or_insert_text("content");
        let full = {
            let txn = doc.transact();
            text.get_string(&txn)
        };
        let at = full
            .find("permalink: plan")
            .expect("the base engram's own line")
            + "permalink: ".len();
        let mut txn = doc.transact_mut();
        text.remove_range(&mut txn, at as u32, 4);
        text.insert(&mut txn, at as u32, "fresh");
        txn.encode_update_v1()
    };
    joined
        .session
        .handle_frame(
            joined.conn,
            &Message::Sync(SyncMessage::Update(update)).encode_v1(),
        )
        .await;

    let refused = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .expect_err("the folder took her address while its rooms were closing");
    let words = refused.to_string();
    assert!(
        words.contains("fresh.md") && words.contains("alice"),
        "the refusal names her path and her name: {words}"
    );
    // And it says what happened, because the collision is not one the operator
    // could have seen when they answered the plan: the folder moved under them
    // while this call was closing its rooms.
    assert!(
        words.contains("The folder changed while this domain's co-editing rooms were being closed")
            && words.contains("the domain reviews changes again")
            && words.contains("out-of-band work"),
        "the refusal says why it could not have been foreseen, and where the change went: {words}"
    );

    // Nothing was folded, and the domain is reviewing again: the same call
    // works once somebody has given one of the two engrams an address of its
    // own.
    assert_eq!(review_key(&f, "team"), Some("overlay".to_string()));
    assert_eq!(
        f.held("team", "alice")
            .await
            .into_iter()
            .map(|(path, _, tomb)| (path, tomb))
            .collect::<Vec<_>>(),
        vec![("fresh.md".to_string(), false)],
        "her draft is where it was"
    );
    assert!(
        !f.domain_root("team").join("fresh.md").exists(),
        "and no fold reached the folder"
    );
    // The room's own save DID land - it is an out-of-band edit of the tree now,
    // which `origin status` names for a reviewing domain - and the index takes
    // it without complaint, which is the wedge this refusal exists to prevent.
    assert!(
        std::fs::read_to_string(f.domain_root("team").join("plan.md"))
            .unwrap()
            .contains("permalink: fresh"),
        "the room's save is what the file says"
    );
    f.engine
        .sync(None)
        .await
        .expect("and the domain still syncs, which a wedged fold would have ended");
}

/// A `direct` on a domain that already takes changes directly is a statement of
/// what holds, not a verb: it closes nobody's co-editing room and syncs
/// nothing.
///
/// The conjunction behind it is what keeps the mid-fold recovery alive - a
/// domain whose key has already come off but whose overlay is not empty still
/// has to fold - so both halves are asserted here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_a_domain_that_never_reviewed_changes_nothing() {
    let f = fixture().await;
    let sessions = crystalline_service::collab::session::CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    let _joined = sessions.join("team", "plan", None).await.unwrap();

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(receipt["applied"], serde_json::json!(true));
    assert_eq!(
        receipt["rooms_closed"],
        serde_json::json!(0),
        "nobody's editor was closed to state what already held: {receipt}"
    );
    assert_eq!(
        sessions.session_count().await,
        1,
        "and the room is still open"
    );

    // The other half of the conjunction: a domain the key has already come off
    // but whose overlay is not empty is the recovery path, and it runs.
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        receipt["folded"],
        serde_json::json!([{ "actor": "alice", "written": 1, "deleted": 0 }]),
        "the fold a half-finished call left behind still lands: {receipt}"
    );
    assert!(f.domain_root("team").join("fresh.md").exists());
}

// --- one view of what is real to an actor -----------------------------------

/// A base engram this reader deletes, so a tombstone is one of the four shapes.
const OLD: &str = "---\ntype: engram\ntitle: Old\npermalink: old\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-02\n---\n\n# Old\n\n- [decision] on its way out #team\n";
/// A base engram this reader renames, which is the shape a projection gets
/// wrong: a tombstone at the old path and an entry at the new one carrying the
/// same address.
const MOVING: &str = "---\ntype: engram\ntitle: Moving\npermalink: moving\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-02\n---\n\n# Moving\n\n- [decision] about to be renamed #team\n";

/// The paths a surface says stand, sorted, as one comparable list.
fn sorted(mut paths: Vec<String>) -> Vec<String> {
    paths.sort();
    paths
}

/// Four surfaces that each used to derive their own projection of an overlay -
/// the fold plan, the staged share tree, the sweep's listing and a browse level
/// - asked about one actor holding all four shapes at once, and made to agree.
///
/// The fourth shape is the one the Task 7 review actually caught drifting: a
/// rename inside one overlay is a PAIR, a tombstone at the old path and an
/// entry at the new one carrying the same address, and a projection that does
/// not subtract the tombstone calls it a collision on one surface and folds it
/// without complaint on another.
#[tokio::test]
async fn one_view_answers_the_fold_the_share_the_sweep_and_the_browse() {
    let f = reviewed_origin_fixture().await;
    let root = f.domain_root("team");
    std::fs::write(root.join("old.md"), OLD).unwrap();
    std::fs::write(root.join("moving.md"), MOVING).unwrap();
    f.engine.sync(None).await.unwrap();
    // The folder is exactly what the team reviewed, so nothing here is
    // out-of-band work and the share below detects the overlay alone.
    f.snapshot_origin("team");
    // ...and the copies a pull records beside the stamps, which are the side a
    // share of a reviewing domain stages its tree from.
    for entry in walkdir::WalkDir::new(&root).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = std::fs::read(entry.path()).unwrap();
        crystalline_remote::state::write_base_file(&f.origins.join("team"), &rel, &bytes).unwrap();
    }

    let owner = Scope::Unrestricted;
    let who = Some("claude-code/2.0");

    // 1. a draft over a base file.
    let checksum = f.engine.read_engram(&read("plan"), &owner).await.unwrap()["checksum"]
        .as_str()
        .unwrap()
        .to_string();
    f.engine
        .save_engram(
            &crystalline_service::params::SaveParams {
                domain: "team".to_string(),
                identifier: "plan".to_string(),
                content: PLAN.replace("title: Plan", "title: The owner's Plan"),
                expected_checksum: checksum,
            },
            &owner,
        )
        .await
        .unwrap();
    // 2. a draft at a path no file holds.
    f.engine
        .write_engram_as(
            &WriteParams {
                folder: Some("notes".to_string()),
                ..write_params("team", "Fresh", "- [idea] a page only the owner has #team")
            },
            who,
            &owner,
        )
        .await
        .unwrap();
    // 3. a tombstone.
    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "old".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            who,
            &owner,
        )
        .await
        .unwrap();
    // 4. a rename: a tombstone at the old path plus an entry at the new one.
    f.engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: "moving".to_string(),
                domain: "team".to_string(),
                destination: "archive/moving.md".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &owner,
        )
        .await
        .unwrap();

    // What this actor's view of the folder holds, which every surface below has
    // to answer with.
    let standing = [
        "MANIFEST.md".to_string(),
        "archive/moving.md".to_string(),
        "notes/fresh.md".to_string(),
        "plan.md".to_string(),
    ];
    let gone = vec!["moving.md".to_string(), "old.md".to_string()];

    // The browse level: the folders a draft invented are in the tree and the
    // paths this actor deleted are not.
    let browse = f
        .engine
        .browse_domain(
            &crystalline_service::params::BrowseParams {
                domain: "team".to_string(),
                path: None,
                depth: None,
                glob: None,
            },
            &owner,
        )
        .await
        .unwrap();
    let level: Vec<String> = browse["engrams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        sorted(level.clone()),
        vec!["MANIFEST.md".to_string(), "plan.md".to_string()],
        "the root level is the base minus this actor's deletions: {browse}"
    );
    assert_eq!(
        browse["folders"],
        serde_json::json!(["archive", "notes"]),
        "and both folders a draft invented are in the tree: {browse}"
    );

    // The sweep: the same listing, counted.
    let sweep = f
        .engine
        .evolve_engrams(
            &crystalline_service::params::EvolveParams {
                domains: vec!["team".to_string()],
                ..Default::default()
            },
            &owner,
        )
        .await
        .unwrap();
    assert_eq!(
        sweep["engrams_scanned"],
        serde_json::json!(standing.len()),
        "the sweep scans exactly what this actor's view holds: {sweep}"
    );

    // The fold plan: every entry, and not one of them a conflict.
    let plan = f
        .engine
        .set_review_mode("team", None, ReviewModeConfirm::Preview, &owner)
        .await
        .unwrap();
    let entries = plan_entries(&plan, "owner");
    let planned_gone: Vec<String> = entries
        .iter()
        .filter(|(_, tombstone, _)| *tombstone)
        .map(|(path, _, _)| path.clone())
        .collect();
    let planned_standing: Vec<String> = entries
        .iter()
        .filter(|(_, tombstone, _)| !*tombstone)
        .map(|(path, _, _)| path.clone())
        .collect();
    assert_eq!(sorted(planned_gone), gone, "the plan's deletions: {plan}");
    assert_eq!(
        sorted(planned_standing),
        vec![
            "archive/moving.md".to_string(),
            "notes/fresh.md".to_string(),
            "plan.md".to_string()
        ],
        "the plan's drafts: {plan}"
    );
    assert!(
        entries.iter().all(|(_, _, conflict)| !*conflict),
        "and the rename is not a collision on this surface either: {plan}"
    );

    // The staged share tree: the same paths, as a delta against the folder.
    let share = f
        .engine
        .origin_share("team", None, None, None, None, ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(share["outcome"], "proposed", "{share}");
    let added: Vec<String> = share["added"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect();
    let updated: Vec<String> = share["updated"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect();
    let deleted: Vec<String> = share["deleted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect();
    let mut shared_standing = added;
    shared_standing.extend(updated);
    assert_eq!(
        sorted(shared_standing),
        vec![
            "archive/moving.md".to_string(),
            "notes/fresh.md".to_string(),
            "plan.md".to_string()
        ],
        "the share carries exactly the paths that stand in this actor's view: {share}"
    );
    assert_eq!(
        sorted(deleted),
        gone,
        "and takes away exactly the ones they deleted: {share}"
    );
}

/// A domain that takes changes directly is byte for byte what it was before the
/// dimension existed: the write is the file, the read is the file, and nobody
/// holds a draft of anything.
#[tokio::test]
async fn a_direct_domain_reads_and_writes_byte_for_byte_through_the_view() {
    let f = fixture().await;
    let owner = Scope::Unrestricted;

    f.engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] straight into the folder #team"),
            Some("claude-code/2.0"),
            &owner,
        )
        .await
        .unwrap();

    let on_disk = std::fs::read_to_string(f.domain_root("team").join("fresh.md"))
        .expect("a direct write is the file");
    assert!(on_disk.contains("straight into the folder"));
    assert_eq!(
        f.reads("fresh", &owner).await.unwrap(),
        on_disk,
        "and the read is that same file, byte for byte"
    );
    assert_eq!(
        f.reads("plan", &account("alice")).await.unwrap(),
        std::fs::read_to_string(f.domain_root("team").join("plan.md")).unwrap(),
        "for everybody, whoever they are"
    );
    for actor in ["", "owner", "alice"] {
        assert!(
            f.held("team", actor).await.is_empty(),
            "and no view of a direct domain holds a draft of anything"
        );
    }
}

/// The registered-set screen composes ahead of the actor dimension, never
/// behind it: a draft of alice's in a domain a reader may not see is absent
/// from every surface, and so is the domain.
#[tokio::test]
async fn a_draft_in_a_hidden_domain_is_still_invisible_through_the_view() {
    let f = screened_fixture().await;
    let alice = account("alice");
    let out = account("out");
    f.engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] a page only alice has #team"),
            Some("claude-code/2.0-for-alice"),
            &alice,
        )
        .await
        .unwrap();

    let browse = f
        .engine
        .browse_domain(
            &crystalline_service::params::BrowseParams {
                domain: "team".to_string(),
                path: None,
                depth: None,
                glob: None,
            },
            &out,
        )
        .await
        .expect_err("a browse of a domain this reader may not see is an unknown domain");
    assert!(
        browse.to_string().contains("team") && !browse.to_string().contains("Fresh"),
        "and it says nothing about what is in there: {browse}"
    );

    let sweep = f
        .engine
        .evolve_engrams(
            &crystalline_service::params::EvolveParams {
                domains: vec!["team".to_string()],
                ..Default::default()
            },
            &out,
        )
        .await
        .expect_err("and so is a sweep of it");
    assert!(!sweep.to_string().contains("Fresh"), "{sweep}");

    let read = f.reads("fresh", &out).await.expect_err("and so is a read");
    assert!(!read.contains("only alice has"), "{read}");
    assert!(
        f.reads("fresh", &alice)
            .await
            .unwrap()
            .contains("only alice has"),
        "while her own draft still reads for her"
    );
}

/// A reader with no identity is not a refusal on the read side and is one on
/// the write side, and the asymmetry is the whole of it: they read the folder
/// the team reviewed, which is a complete answer, and they cannot write,
/// because there is no draft for the write to join.
#[tokio::test]
async fn a_write_with_no_identity_still_refuses_and_a_read_still_answers_the_base() {
    let f = review_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;

    let err = f
        .engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] nobody in particular #team"),
            None,
            &Scope::Anonymous,
        )
        .await
        .expect_err("a write with no identity is refused");
    assert_eq!(err.to_string(), crystalline_service::OVERLAY_NEEDS_IDENTITY);

    let base = f
        .reads("plan", &Scope::Anonymous)
        .await
        .expect("and the read answers rather than refusing");
    assert_eq!(
        base, PLAN,
        "with the folder the team reviewed, and nobody's draft of it"
    );
}

/// Every function in this crate's `src` that calls `needle`, as
/// `(file, enclosing fn)`, sorted and deduplicated. The scan covers the
/// identity, engine and REST crates' `src` too, and the remote crate's, where
/// the pull and share plumbing lives.
///
/// The mechanism both allow-list guards below share, rather than two copies of
/// it: they pin two different seams onto another actor's rows and they have to
/// pin them the same way, or the newer one drifts into being weaker than the
/// older.
///
/// A source scan rather than a behavioural assertion, for the reason the index
/// census guard is one: the failure these pin is a call site added later in the
/// wrong place, which no request can be written to provoke in advance. And they
/// name the ENCLOSING FUNCTION rather than the file, because every read verb
/// lives in `engine.rs` too: a file-level allow-list would let `read_engram`
/// reach another actor's drafts and stay green.
fn call_sites(needle: &str) -> Vec<(String, String)> {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let roots = [
        "src",
        "../identity/src",
        "../engine/src",
        "../rest/src",
        "../remote/src",
    ]
    .map(|dir| manifest.join(dir));
    /// The name a line declares a function under, if it declares one.
    fn declared_fn(line: &str) -> Option<&str> {
        let rest = line.trim_start();
        let rest = rest
            .strip_prefix("pub(crate) ")
            .or_else(|| rest.strip_prefix("pub(super) "))
            .or_else(|| rest.strip_prefix("pub "))
            .unwrap_or(rest);
        let rest = rest.strip_prefix("async ").unwrap_or(rest);
        let rest = rest.strip_prefix("fn ")?;
        let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
        Some(&rest[..end])
    }
    let mut found: Vec<(String, String)> = Vec::new();
    for entry in roots
        .iter()
        .flat_map(|src| walkdir::WalkDir::new(src).into_iter().flatten())
    {
        if entry.path().extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        // A section file of the engine directory answers as the one file
        // it was cut from, so the allow-lists below keep naming `engine.rs`
        // and stay exactly as strict as they were.
        let in_engine_dir = entry
            .path()
            .parent()
            .and_then(|dir| dir.file_name())
            .is_some_and(|name| name == "engine");
        let file = if in_engine_dir {
            "engine.rs".to_string()
        } else {
            entry
                .path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string()
        };
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if !line.contains(needle) {
                continue;
            }
            // The nearest `fn` at or above the call site: whose code this is.
            let owner = (0..=i)
                .rev()
                .find_map(|j| declared_fn(lines[j]))
                .unwrap_or("<file scope>")
                .to_string();
            found.push((file.clone(), owner));
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Assert that `needle` is called from exactly `allowed`, and say what strayed.
fn only_these_reach(needle: &str, allowed: &[(&str, &str)], complaint: &str) {
    let mut expected: Vec<(String, String)> = allowed
        .iter()
        .map(|(f, n)| ((*f).to_string(), (*n).to_string()))
        .collect();
    expected.sort();
    assert_eq!(call_sites(needle), expected, "{complaint}");
}

const MANIFEST_READ_ONLY: &str = "---\ntype: manifest\ntitle: team\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\nread_only: on\n---\n\n# team\n\n## Scope\n\n- The shared domain\n\n## When to Use\n\n- Route here for team work\n";

/// A reviewing domain parks every write in its author's draft, and a draft
/// cannot be shared while the domain is read-only. So the switch-off lands
/// in the folder the team reviewed, and nowhere else.
#[tokio::test]
async fn the_owner_switches_read_only_off_in_a_reviewing_domain() {
    let f = build_fixture(MANIFEST_READ_ONLY, true, true, None, false, false).await;
    let answer = f
        .engine
        .set_manifest_policies(
            "team",
            &[("read_only".into(), "off".into())],
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(answer["draft"], false, "not a draft");
    let folder = std::fs::read_to_string(f.root.join("team/MANIFEST.md")).unwrap();
    assert!(folder.contains("read_only: off"), "{folder}");
    assert!(!f.engine.domain_is_read_only("team").await);
}

/// The view that skips the read-only check has one caller: the owner's
/// switch-off in `edit_manifest_policies`, which `set_manifest_policies`,
/// REST PATCH, Fluid's policies card and `configure` all reach.
#[test]
fn only_edit_manifest_policies_reaches_the_unlock_view() {
    only_these_reach(
        "DomainView::for_unlock(",
        &[("engine.rs", "edit_manifest_policies")],
        "the write view that skips the read-only check is reachable from somewhere other than \
         the owner's switch-off; a write through it lands in a read-only domain",
    );
}

/// Every function that refuses on a read-only instance writes something. Each
/// one either enters a write view (which checks the domain flag), checks the
/// flag by hand, or is listed below as instance-wide: it writes the
/// configuration, a credential or a registration, never into a domain.
#[test]
fn every_instance_write_guard_meets_the_domain_flag() {
    let guarded = call_sites("Err(EngineError::ReadOnly)");
    let meets: std::collections::BTreeSet<(String, String)> = [
        "DomainView::for_write(",
        "DomainView::for_write_joined(",
        "refuse_read_only_domain(",
        // The read-only half alone, for a preview that must claim no host lock.
        "refuse_read_only_flag(",
        "domain_is_read_only(",
        // The lock or an archived GitHub repository (`Engine::writes_refused`).
        "writes_refused(",
    ]
    .iter()
    .flat_map(|needle| call_sites(needle))
    .collect();
    let instance_wide: &[(&str, &str)] = &[
        // The configuration and the harness decisions it records (the
        // bodies behind `configure`, `provision` and their operator forms).
        ("engine.rs", "configure_frozen"),
        ("engine.rs", "provision_frozen"),
        // A connected machine's harness decision, kept on its account here.
        ("engine.rs", "provision_on_account"),
        // The reconcile the poll runs for connected domains: harness files.
        ("engine.rs", "provision_in_background"),
        // A registration, which writes the config and a MANIFEST scaffold
        // for a domain that is not read-only yet.
        ("engine.rs", "domain_add_local_as"),
        ("engine.rs", "domain_add_virtual_as"),
        ("engine.rs", "origin_add_with_progress_as"),
        // The answer to a rename a MANIFEST made, which is configuration;
        // finishing it respells links only in the domains the caller can
        // write, which leaves every read-only domain out (`writable_domains`).
        ("engine.rs", "open_rename_question"),
        ("engine.rs", "finish_rename_questions"),
        // Ending a registration (decision D6).
        ("engine.rs", "unregister_domain"),
        ("engine.rs", "domain_remove"),
        // Putting paths back the way the team has them: the direction a pull
        // goes, so it stays allowed (decision D5).
        ("engine.rs", "discard_local_changes"),
        // An admin ending what a removed account left: the same direction.
        ("engine.rs", "discard_account_drafts"),
        // The GitHub connection and identities.
        ("engine.rs", "connect_github_identity_token"),
        ("engine.rs", "connect_with_token"),
        ("engine.rs", "disconnect_github_identity"),
        ("engine.rs", "github_disconnect"),
        // The instance's GitHub App, a credential like the connection, and
        // the same save when GitHub created it from the manifest.
        ("engine.rs", "create_github_app"),
        ("engine.rs", "remove_github_app"),
        ("engine.rs", "set_github_app"),
        ("engine.rs", "start_device_connect"),
        ("engine.rs", "start_github_identity_device_flow"),
        // A person's GitHub link: a credential and an accounts row.
        ("engine.rs", "link_github_begun"),
        ("engine.rs", "mint_github_link"),
        ("engine.rs", "start_github_link_device_flow"),
        ("engine.rs", "unlink_github"),
    ];
    let mut strays: Vec<&(String, String)> = guarded
        .iter()
        .filter(|site| !meets.contains(*site))
        .filter(|(file, name)| !instance_wide.contains(&(file.as_str(), name.as_str())))
        .collect();
    strays.sort();
    assert!(
        strays.is_empty(),
        "these refuse on a read-only instance and never meet the read-only domain check; \
         add `refuse_read_only_domain` to each, or list it as instance-wide with the reason: {strays:?}"
    );
    for (file, name) in instance_wide {
        assert!(
            guarded.iter().any(|(f, n)| f == file && n == name),
            "`{name}` is listed as instance-wide but no longer refuses on a read-only instance; drop it"
        );
    }
}

/// Another actor's view is buildable, because the fold, a withdrawal, a
/// conflict resolution, a share and the convergence a pull runs all
/// legitimately name somebody who is not the caller - and it is reachable from
/// those surfaces alone.
///
/// A source scan rather than a behavioural assertion, for the reason the index
/// census guard is one: the failure this pins is a call site added later in the
/// wrong place, which no read request can be written to provoke in advance. And
/// it names the ENCLOSING FUNCTION rather than the file, because every read
/// verb lives in `engine.rs` too: a file-level allow-list would let
/// `read_engram` reach another actor's drafts and stay green.
#[test]
fn another_actors_view_is_reached_only_by_the_owner_gated_surfaces() {
    let allowed = [
        // The constructor itself.
        ("domain_view.rs", "for_actor"),
        // The convergence pass a pull runs, which walks every actor's entries
        // (or, for a preview, only the caller's own).
        ("engine.rs", "converge_overlays_of"),
        // ...and the rename it performs when the base carried the draft along.
        ("engine.rs", "move_draft_with_the_base"),
        // The fold, which ends every actor's drafts on the way out.
        ("engine.rs", "leave_review_mode"),
        // A withdrawal, which takes back what one actor proposed.
        ("engine.rs", "revert_into_overlay"),
        // The per-path discard of local changes, whose actor is the acting
        // `ShareActor` resolved through `overlay_share_identity` - the caller's
        // own identity, never a name a request carried.
        ("engine.rs", "discard_into_overlay"),
        // An admin's explicit end of the drafts a removed account left: the
        // name comes from an admin-only route with no account under it, and it
        // answers no reader.
        ("engine.rs", "discard_in_domain"),
        // A conflict resolution inside one actor's own draft.
        ("engine.rs", "resolve_in_overlay"),
        // A `#[cfg(test)]` unit test standing in for an open co-editing room,
        // to pin that a room's save into a domain a connected server hides
        // is refused. It answers no reader.
        ("engine.rs", "a_room_save_into_a_hidden_domain_is_refused"),
        // The same kind of unit test, standing in for a room's draft save
        // to pin that a MANIFEST never becomes a skill. It answers no reader.
        (
            "engine.rs",
            "a_room_draft_save_never_makes_the_manifest_a_skill",
        ),
        // A share resolved through `ShareActor`.
        ("engine.rs", "stage_overlay_share"),
        // A write made INSIDE somebody else's draft: the one write-side
        // caller, and the only one there will be. A join is not something a
        // request asserts - it is a record this process minted, for an account
        // that presented a share-link the draft's own author minted on that
        // draft - so the owner it names is the store's word rather than the
        // caller's. See `DomainView::for_write_joined`, which spells out the
        // three checks that still stand between a join and a write.
        ("domain_view.rs", "for_write_joined"),
        // The co-editing saver: a room is a room over ONE overlay document,
        // and this is the view it reads and writes that document through. The
        // owner never comes from the socket - it comes from the key the room
        // was opened under, and the collab upgrade route is what decided that
        // key: your own document needs nothing, and somebody else's needs a
        // live share-link of that author's naming you plus a live join this
        // session opened on it. See `room_view` in
        // crates/engine/src/collab/session.rs.
        ("session.rs", "room_view"),
    ];
    only_these_reach(
        "for_actor(",
        &allowed,
        "somebody else's view is reachable from a function that is not one of the owner-gated \
         surfaces; a read verb that reaches it answers one reader with another reader's drafts",
    );
}

/// The OTHER seam onto another actor's rows, held to the same rule by the same
/// mechanism.
///
/// `Engine::overlay_draft_at` reads one named actor's draft at one path without
/// building a view at all, so the `for_actor` guard above says nothing about
/// it - and it is the door the share-link surface actually goes through. Left
/// to a doc comment it would be one call site away from answering a reader with
/// another reader's unshared work, which is the single worst failure this mode
/// can have.
///
/// What makes each caller safe is the same thing in two forms: the actor it
/// names comes from the caller's OWN identity (the author surfaces) or from a
/// grant row this instance minted (the grantee surfaces). No caller takes an
/// actor from a request, and a caller that did would have to be added here.
#[test]
fn another_actors_draft_is_read_only_by_the_grant_surface() {
    let allowed = [
        // The seam itself.
        ("engine.rs", "overlay_draft_at"),
        // Minting a link and listing the links on a draft, both of which name
        // the CALLER's own account - so these read nobody else's rows at all,
        // and are here because the scan cannot tell that from the outside.
        ("draft_links.rs", "mint"),
        ("draft_links.rs", "list"),
        // Redeeming a link and joining the draft it opens: the actor is the
        // grant row's `owner`, written when its author minted the link.
        ("draft_links.rs", "open_link"),
        // The same two steps for a session with no browser to take them in:
        // an agent presenting the link in a verb. The owner is the grant
        // row's, exactly as it is above, and the freshness check is the same
        // one - a link outlives the draft it was for, and a join into a draft
        // that is gone is a join to nothing.
        ("engine.rs", "open_share_link"),
        // The read a grant widens, at the one draft the grant names, and the
        // join refusal an unjoined edit or save of that same name gets. The
        // owner is the grant row's.
        ("engine.rs", "granted_answer"),
        // Which granted draft a name opens, for the two surfaces that have a
        // name rather than a path: the teaching refusal for a write that named
        // a draft the caller's own view cannot resolve, and the collab upgrade
        // deciding whose document a room is over. Both take the owner from a
        // grant row this instance minted, never from the request - the caller
        // may SAY whose draft they mean, and this is what checks it.
        ("engine.rs", "granted_draft_named"),
        // The freshness check in front of that refusal: a link whose draft has
        // gone refuses nothing. `screen_granted_path` reaches it through this
        // one, which a capture calls directly to name the path it built.
        ("engine.rs", "screen_granted_path_named"),
        // Which of the owner's files a join carries: the references are read
        // off the granted draft itself.
        ("engine.rs", "screen_joined_attachment"),
    ];
    only_these_reach(
        "overlay_draft_at(",
        &allowed,
        "another actor's draft is read from a function that is not one of the share-link \
         surfaces; a read that reaches it answers one reader with another reader's unshared work",
    );
}

/// The THIRD seam, and the one the other two say nothing about: where an
/// overlay row goes away, which is where its share-links and its joins have to
/// go away with it.
///
/// A grant lasts exactly as long as the thing it grants. A row that is taken
/// away while a link on it stands leaves that link merely dormant, to spring
/// back onto whatever its author drafts at the path next - a different text,
/// written after they took the first one back, handed to somebody neither of
/// them would have told - and leaves whoever was inside it writing into an
/// entry that is not there. So the ending is not a thing each verb remembers:
/// it lives at the two places a row can stop being a draft, and this pins that
/// there are still only two.
///
/// * **Removed** - the row goes, which only `DomainView::clear_row` does. The
///   discard, the fold, a withdrawal, a conflict resolution, a settled
///   convergence and both of a rename's undo paths all reach it through
///   `DomainView::drop`, which ends the links beside it, so each inherits the
///   ending rather than repeating it. Its one other caller is
///   `DomainView::drop_mid_move`, the second guard below: a move's source is
///   taken away before the move is finished, so its ending waits for the
///   destination rather than firing on the way to a move that may not happen.
/// * **Replaced** - the row stays and stops being a draft of the page,
///   standing as this actor's deletion of what the team holds instead. Two
///   verbs do that, the delete and the move's source half, and each ends the
///   grants itself beside its call to the drop.
///
/// The WRITER is deliberately no such seam: a draft being saved is the same
/// draft, and ending its links on every save would mean a grant that survived
/// only until its author next typed.
///
/// A source scan for the reason the two guards above are one - the failure it
/// pins is a call site added later in the wrong place, which no request can be
/// written to provoke in advance. It walks every crate cut out of
/// crystalline-service, which is the frame that matters: the index crate holds
/// the two backend implementations of the clearing statement, and a caller
/// that took a row away without ending its grants would be added here, above
/// them.
///
/// **Each needle is attributed to the nearest preceding `fn`, not to the file
/// it is in and not to the call's true dynamic caller.** That is why every
/// allow-list here is `(file, fn)` pairs rather than bare file names: a needle
/// two lines under `async fn clear_row(...) {` is blamed on `clear_row` even
/// though the actual call is `self.clear_row(...)` inside `drop`, wherever
/// `drop`'s own body happens to sit relative to the needle. It is also why a
/// needle inside a `fn` nested inside another can be misattributed to the
/// inner one when the scanner is looking for the OUTER one - pinned as a
/// synthetic case rather than a live finding by
/// `collab_agent.rs`'s `declared_fn_re_attributes_lines_after_a_nested_fn`,
/// for the identical `declared_fn` shape that guard shares with this one.
#[test]
fn an_overlay_row_goes_away_only_where_its_grants_and_joins_end() {
    only_these_reach(
        "clear_overlay_entry(",
        // The one remover, private to the view and reached by its two
        // wrappers: `drop`, which ends the links and joins after its
        // transaction commits, and `drop_mid_move`, whose caller ends them
        // once the move it is half of has happened.
        &[("domain_view.rs", "clear_row")],
        "an overlay row is cleared from a function that is not the removal seam; a draft taken away          there keeps its share-links, which spring back onto whatever its author drafts at that          path next, and keeps the sessions that were writing inside it",
    );
    only_these_reach(
        "write_overlay_tombstone(",
        &[
            // The seam itself.
            ("engine.rs", "write_overlay_tombstone"),
            // This actor's deletion of the page the team holds, standing where
            // their draft of it stood. Ends the grants beside it.
            ("engine.rs", "delete_engram_as"),
            // The source half of a rename, which is the same replacement at
            // the path the draft left. Ends the grants beside it too.
            ("domain_view.rs", "move_within"),
        ],
        "a draft is replaced by a tombstone from a function that does not end its grants and          joins; the row is no longer a draft of that page, so a link on it opens something its          author never shared and a session inside it is inside somebody's deletion",
    );
    // The one caller `clear_overlay_entry(`'s own scan cannot see: it is pinned
    // to `clear_row` alone, but `clear_row` itself is unpinned, so a third
    // caller added directly to it would reach the index without ending
    // anybody's grants or joins and this file would say nothing. `drop` and
    // `drop_mid_move` (the wrapper itself, `drop`'s two-guard sibling below)
    // are its only two, and `clear_row`'s own definition line is the third
    // entry - the needle sits in its own declaration.
    only_these_reach(
        "clear_row(",
        &[
            // The seam's own definition.
            ("domain_view.rs", "clear_row"),
            // Its two callers, the same two `clear_overlay_entry(`'s scan
            // names one level further in.
            ("domain_view.rs", "drop"),
            ("domain_view.rs", "drop_mid_move"),
        ],
        "an overlay row is removed from a function that is not one of clear_row's two wrappers; a          third caller here would take a row away without the removal seam's own guarantee that          ending its share-links and joins is never skipped",
    );
}

/// And the removal that defers its ending is the move's source alone.
///
/// A move is two writes, and until the second lands the move has not happened:
/// the source goes back to exactly what its author held. So the source's
/// removal must not end their share-links on the way to a move that may fail -
/// and nothing else may borrow that deferral, because a verb that took a row
/// away and ended nothing would leave a link standing on a draft that is not
/// there, ready to spring back onto whatever its author drafts at that path
/// next.
///
/// Both movers end the links themselves once the destination has landed, which
/// no scan can see; what this pins is that there are only the two of them.
#[test]
fn the_move_source_is_the_only_deferred_removal() {
    only_these_reach(
        "drop_mid_move(",
        &[
            // The wrapper itself.
            ("domain_view.rs", "drop_mid_move"),
            // The author's own rename: its source half, and the rollback that
            // puts the source back when the destination would not take it.
            ("domain_view.rs", "move_within"),
            // The rename a pull performs when the base carried the draft
            // along, which never touches the move verb.
            ("engine.rs", "move_draft_with_the_base"),
        ],
        "a removal defers the ending of a draft's share-links and joins from a function that is \
         not one half of a move; whatever it takes away, nothing ends the links on it, and the \
         next draft at that path inherits them",
    );
}

// --- Task 11c: links resolve onto the author's own drafts -------------------

/// A base engram that points at the plan, for the tests about what a team link
/// means to a reader who has redrafted or deleted what it points at.
const CHARTER: &str = "---\ntype: engram\ntitle: Charter\npermalink: charter\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-02\n---\n\n# Charter\n\n- relates_to [[Plan]]\n- cites [[Nobody Wrote This]]\n";

impl Fixture {
    /// One base file written into the folder the team shares, and indexed.
    async fn base_file(&self, domain: &str, path: &str, text: &str) {
        std::fs::write(self.domain_root(domain).join(path), text).unwrap();
        self.engine.sync(None).await.unwrap();
    }

    /// One reader's whole `read_engram` answer.
    async fn reads_json(&self, identifier: &str, scope: &Scope) -> serde_json::Value {
        self.engine
            .read_engram(&read(identifier), scope)
            .await
            .unwrap()
    }

    /// One reader's context slice around an anchor.
    async fn context(
        &self,
        anchor: &str,
        scope: &Scope,
    ) -> crystalline_service::engine::Result<serde_json::Value> {
        self.engine
            .build_context(
                &crystalline_service::params::ContextParams {
                    anchor: anchor.to_string(),
                    depth: Some(1),
                    domains: Vec::new(),
                    timeframe: None,
                    max_related: None,
                },
                scope,
            )
            .await
    }
}

/// The permalinks of a slice's nodes, sorted, each marked when the payload
/// calls it the reader's own draft.
fn slice_nodes(value: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = value["nodes"]
        .as_array()
        .expect("the slice lists nodes")
        .iter()
        .map(|n| {
            let mark = if n["draft"] == serde_json::json!(true) {
                "*"
            } else {
                ""
            };
            format!("{}{mark}", n["permalink"].as_str().unwrap())
        })
        .collect();
    out.sort();
    out
}

/// Whether each relation and prose link of a read answers to something, in the
/// order the document wrote them.
fn ref_verdicts(value: &serde_json::Value) -> Vec<bool> {
    value["relations"]
        .as_array()
        .unwrap()
        .iter()
        .chain(value["links"].as_array().unwrap())
        .map(|r| r["resolved"] == serde_json::json!(true))
        .collect()
}

/// Two drafts that point at each other are an edge, for the one person who can
/// read both of them.
///
/// The case the whole task exists for: somebody drafting several pages at once
/// works the way they work in a direct domain, so the link between two of their
/// own drafts has to be a link. It is theirs alone, because a draft is one
/// person's private reading of a page and an edge onto one would tell everybody
/// else that it exists.
#[tokio::test]
async fn two_drafts_linking_each_other_form_an_edge_for_their_author_only() {
    let f = review_fixture().await;
    let alice = account("alice");
    let bob = account("bob");

    for (title, body) in [
        (
            "Fresh",
            "- [idea] the first half #team\n\n- relates_to [[Plan Two]]",
        ),
        (
            "Plan Two",
            "- [idea] the second half #team\n\n- relates_to [[Fresh]]",
        ),
    ] {
        f.engine
            .write_engram_as(&write_params("team", title, body), None, &alice)
            .await
            .unwrap();
    }

    assert_eq!(
        slice_nodes(&f.context("crystalline://team/fresh", &alice).await.unwrap()),
        vec!["fresh*".to_string(), "plan-two*".to_string()],
        "from one of her drafts she reaches the other, and both say they are hers"
    );
    assert_eq!(
        slice_nodes(
            &f.context("crystalline://team/plan-two", &alice)
                .await
                .unwrap()
        ),
        vec!["fresh*".to_string(), "plan-two*".to_string()],
        "and the same from the other end"
    );

    for stranger in [&bob, &Scope::Anonymous] {
        assert!(
            f.context("crystalline://team/fresh", stranger)
                .await
                .is_err(),
            "her draft is no anchor of theirs"
        );
        assert_eq!(
            slice_nodes(
                &f.context("crystalline://team/plan", stranger)
                    .await
                    .unwrap()
            ),
            vec!["plan".to_string()],
            "and neither draft is anywhere in the graph the team's files draw"
        );
    }
}

/// A team link into a page one reader has deleted is broken for that reader and
/// sound for everybody else.
///
/// The link is written in a file nobody has touched. What differs is the view it
/// is read in: her deletion is a deletion, so the page it names is not there for
/// her, and saying otherwise would be the deletion undone by a link.
#[tokio::test]
async fn a_base_link_into_a_path_the_reader_tombstoned_reads_unresolved_for_them_and_resolved_for_a_stranger()
 {
    let f = review_fixture().await;
    let alice = account("alice");
    let bob = account("bob");
    f.base_file("team", "charter.md", CHARTER).await;

    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "plan".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            None,
            &alice,
        )
        .await
        .unwrap();

    assert_eq!(
        ref_verdicts(&f.reads_json("charter", &alice).await),
        vec![false, false],
        "the charter's link to the plan dangles for her, and so does the one \
         nobody ever wrote"
    );
    assert_eq!(
        ref_verdicts(&f.reads_json("charter", &bob).await),
        vec![true, false],
        "and for him the plan is where it always was"
    );

    let graph = async |scope: &Scope| {
        f.engine
            .graph_neighborhood("crystalline://team/charter", 1, 50, scope)
            .await
            .unwrap()
    };
    assert_eq!(
        slice_nodes(&graph(&alice).await),
        vec!["charter".to_string()],
        "her graph draws no arrow into a page she has deleted"
    );
    assert_eq!(
        slice_nodes(&graph(&bob).await),
        vec!["charter".to_string(), "plan".to_string()],
        "his draws the one the file describes"
    );
}

/// A team link nobody could answer is answered by the reader's own draft.
///
/// The other end of the same sentence. The charter names a page that does not
/// exist; alice writes it, as a draft; for her the link lands, and the sweep
/// and the graph follow it there.
#[tokio::test]
async fn an_unresolved_base_link_that_only_the_readers_draft_answers_reads_resolved_for_them() {
    let f = review_fixture().await;
    let alice = account("alice");
    let bob = account("bob");
    f.base_file("team", "charter.md", CHARTER).await;

    f.engine
        .write_engram_as(
            &write_params(
                "team",
                "Nobody Wrote This",
                "- [idea] somebody did after all #team",
            ),
            None,
            &alice,
        )
        .await
        .unwrap();

    assert_eq!(
        ref_verdicts(&f.reads_json("charter", &alice).await),
        vec![true, true],
        "both of the charter's links land for her now"
    );
    assert_eq!(
        ref_verdicts(&f.reads_json("charter", &bob).await),
        vec![true, false],
        "and the second still dangles for everybody else"
    );
    assert_eq!(
        slice_nodes(
            &f.context("crystalline://team/charter", &alice)
                .await
                .unwrap()
        ),
        vec![
            "charter".to_string(),
            "nobody-wrote-this*".to_string(),
            "plan".to_string()
        ],
        "and her slice walks the team's link onto the page she wrote"
    );
}

/// A draft reached by following a link says it is the reader's own, and a base
/// row beside it says nothing at all.
///
/// One line in the payload, and the silence beside it is the other half: a
/// domain that takes changes directly answers the JSON it always answered.
#[tokio::test]
async fn a_draft_reached_through_build_context_is_marked_the_readers_own() {
    let f = review_fixture().await;
    let alice = account("alice");

    f.engine
        .write_engram_as(
            &write_params(
                "team",
                "Fresh",
                "- [idea] a page only alice has #team\n\n- relates_to [[Plan]]",
            ),
            None,
            &alice,
        )
        .await
        .unwrap();

    assert_eq!(
        slice_nodes(&f.context("crystalline://team/plan", &alice).await.unwrap()),
        vec!["fresh*".to_string(), "plan".to_string()],
        "the base anchor reaches her draft through the draft's own link back, \
         and only the draft is marked"
    );

    let hers = f.reads_json("fresh", &alice).await;
    assert_eq!(
        hers["draft"],
        serde_json::json!(true),
        "reading the draft says the same thing: {hers}"
    );
    let theirs = f.reads_json("plan", &alice).await;
    assert!(
        theirs.get("draft").is_none(),
        "and reading the team's own page says nothing about drafts: {theirs}"
    );
}

/// A reference never lands on somebody else's draft, in any verb.
///
/// The rule that keeps a reviewing domain honest: a resolved edge onto a page
/// only its author can read would tell everybody else the page exists. Task 12's
/// share-link grants are the one thing that will ever widen this, and they widen
/// the candidate set rather than adding a second rule.
#[tokio::test]
async fn another_actors_draft_is_never_a_link_target() {
    let f = review_fixture().await;
    let alice = account("alice");
    let bob = account("bob");

    f.engine
        .write_engram_as(
            &write_params("team", "Fresh", "- [idea] a page only alice has #team"),
            None,
            &alice,
        )
        .await
        .unwrap();
    f.engine
        .write_engram_as(
            &write_params(
                "team",
                "Bobs idea",
                "- [idea] a page only bob has #team\n\n- relates_to [[Fresh]]",
            ),
            None,
            &bob,
        )
        .await
        .unwrap();

    assert_eq!(
        ref_verdicts(&f.reads_json("bobs-idea", &bob).await),
        vec![false],
        "his link names a page he cannot read, so it names nothing"
    );
    assert_eq!(
        slice_nodes(
            &f.context("crystalline://team/bobs-idea", &bob)
                .await
                .unwrap()
        ),
        vec!["bobs-idea*".to_string()],
        "and his graph has no edge to draw"
    );
    assert!(
        f.engine
            .read_engram(&read("bobs-idea"), &alice)
            .await
            .is_err(),
        "and his page is not hers to read at all, which is the same rule said \
         from the other side"
    );
}

/// A draft that goes away takes the links that named it with it, back onto
/// whatever stands at that address now.
///
/// Her own page answered to the title `Plan` while it stood, because her rows
/// come first in her own view. Deleting it drops the row - there is no file
/// underneath to tombstone - and the link she wrote falls back onto the team's
/// page of that name in the same transaction, rather than being left naming a
/// row nobody holds.
#[tokio::test]
async fn a_discarded_draft_releases_the_links_that_pointed_at_it() {
    let f = review_fixture().await;
    let alice = account("alice");

    // A page of her own answering to the team's own title, at a path no file
    // holds. Written as a row directly, because the address gate is what stops
    // a verb from spending an address the folder already holds.
    f.draft(
        "team",
        "alice",
        "her-plan.md",
        "---\ntype: engram\ntitle: Plan\npermalink: her-plan\ntags:\n  - team\nstatus: draft\nrecorded_at: 2026-01-03\n---\n\n# Plan\n\n- [idea] her own plan #team\n",
    )
    .await;
    f.engine
        .write_engram_as(
            &write_params(
                "team",
                "Fresh",
                "- [idea] a page only alice has #team\n\n- relates_to [[Plan]]",
            ),
            None,
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(
        slice_nodes(&f.context("crystalline://team/fresh", &alice).await.unwrap()),
        vec!["fresh*".to_string(), "her-plan*".to_string()]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>(),
        "while her page stands, her link means her page"
    );

    f.engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "her-plan".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            None,
            &alice,
        )
        .await
        .unwrap();

    assert_eq!(
        ref_verdicts(&f.reads_json("fresh", &alice).await),
        vec![true],
        "her link still lands"
    );
    assert_eq!(
        slice_nodes(&f.context("crystalline://team/fresh", &alice).await.unwrap()),
        vec!["fresh*".to_string(), "plan".to_string()],
        "on the team's page of that name, which is what she reads there now"
    );
}

/// A fold leaves every link bound, against the folder the team shares.
///
/// Two drafts that pointed at each other become two files that point at each
/// other, and the answer is the same answer read in a different view: nobody's
/// drafts, nobody's marker, and both links still landing.
#[tokio::test]
async fn a_fold_leaves_every_link_bound_against_the_folder() {
    let f = review_fixture().await;
    let alice = account("alice");

    for (title, body) in [
        (
            "Fresh",
            "- [idea] the first half #team\n\n- relates_to [[Plan Two]]",
        ),
        (
            "Plan Two",
            "- [idea] the second half #team\n\n- relates_to [[Fresh]]",
        ),
    ] {
        f.engine
            .write_engram_as(&write_params("team", title, body), None, &alice)
            .await
            .unwrap();
    }

    let receipt = f
        .engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(receipt["applied"], serde_json::json!(true), "{receipt}");
    f.engine.sync(None).await.unwrap();

    for permalink in ["fresh", "plan-two"] {
        let value = f.reads_json(permalink, &alice).await;
        assert_eq!(
            ref_verdicts(&value),
            vec![true],
            "{permalink} still points at something the team holds: {value}"
        );
        assert!(
            value.get("draft").is_none(),
            "and nobody is drafting it any more: {value}"
        );
    }
    assert_eq!(
        slice_nodes(&f.context("crystalline://team/fresh", &alice).await.unwrap()),
        vec!["fresh".to_string(), "plan-two".to_string()],
        "the pair is the team's graph now"
    );
}

/// **In a domain that reviews changes before they land, the sharing ask on a
/// write receipt counts the ACTING identity's own drafts and nobody else's.**
///
/// The folder on disk says what the team reviewed, so there is no unshared work
/// in it to count; what one person owes the team is their own overlay delta.
/// Counted from the index rows, never by staging the share: staging pulls, and
/// a write receipt is no place for a network call.
#[tokio::test]
async fn the_share_ask_counts_only_the_acting_identitys_drafts() {
    let f = reviewed_origin_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;

    let hers = crystalline_service::nudge::write_verb_trailer(
        &f.engine,
        Some("alice"),
        &Scope::Unrestricted,
    )
    .await
    .expect("alice holds a draft nobody has reviewed");
    assert_eq!(
        hers,
        crystalline_service::nudge::share_nudge_line(1, &["team".to_string()]),
        "her one draft is the one change the ask counts"
    );
    assert!(
        crystalline_service::nudge::write_verb_trailer(
            &f.engine,
            Some("bob"),
            &Scope::Unrestricted
        )
        .await
        .is_none(),
        "bob holds nothing, and alice's draft is not his to share"
    );
}

/// **A direct share of a reviewing domain commits exactly the acting actor's
/// drafts and folds them into the folder at once.**
#[tokio::test]
async fn a_direct_share_of_a_reviewing_domain_commits_the_drafts_and_folds_them() {
    let f = reviewed_direct_origin_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "alice", "fresh.md", ALICE_NEW).await;
    f.draft(
        "team",
        "bob",
        "plan.md",
        &PLAN.replace("as the team has it", "as bob would have it"),
    )
    .await;
    f.draft(
        "team",
        "bob",
        "notes.md",
        &PLAN.replace("permalink: plan", "permalink: notes"),
    )
    .await;

    let receipt = f
        .engine
        .origin_share(
            "team",
            None,
            None,
            None,
            None,
            ShareActor::Account("alice".to_string()),
        )
        .await
        .unwrap();
    assert_eq!(receipt["outcome"], "committed", "{receipt}");
    assert_eq!(receipt["drafts_folded"], 2, "{receipt}");
    let mut carried: Vec<String> = receipt["added"]
        .as_array()
        .unwrap()
        .iter()
        .chain(receipt["updated"].as_array().unwrap())
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    carried.sort();
    assert_eq!(
        carried,
        vec!["fresh.md".to_string(), "plan.md".to_string()],
        "alice's drafts and nobody else's"
    );

    // The reviewed folder now holds her drafts byte for byte, and her rows are gone.
    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("plan.md")).unwrap(),
        ALICE_DRAFT
    );
    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("fresh.md")).unwrap(),
        ALICE_NEW
    );
    let store = f.store.lock().await;
    let id = f.domain_id(&*store, "team").await;
    assert!(
        store.overlay_entries(id, "alice").await.unwrap().is_empty(),
        "alice's drafts became the folder"
    );
    // Bob's draft at a shared path stands as his divergence; his other draft stands untouched.
    let bobs = store.overlay_entries(id, "bob").await.unwrap();
    assert_eq!(bobs.len(), 2, "{bobs:?}");
    drop(store);
    let status = f
        .engine
        .origin_status(Some("team"), false, false, &Scope::Unrestricted)
        .await
        .unwrap();
    let d = &status["domains"][0];
    assert_eq!(d["converged"]["diverged"], 1, "{d}");
    assert_eq!(d["sharing"], "direct", "{d}");
    assert_eq!(d["local_changes"], 0, "the folder equals its base: {d}");
    let pulled = f
        .engine
        .origin_update(Some("team"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(pulled["domains"][0]["up_to_date"], true, "{pulled}");
}

/// The pinned head: the team's copy moved between the engine's own pull and
/// the staged share's inline one, so the share is refused before a single
/// branch write is attempted.
#[tokio::test]
async fn a_pinned_direct_share_whose_branch_moved_is_refused_before_any_commit() {
    let f = reviewed_direct_origin_fixture().await;
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    let mock = f.mock();
    let moved = mock.add_commit(std::collections::BTreeMap::from([
        (
            "MANIFEST.md".to_string(),
            MANIFEST_DIRECT.as_bytes().to_vec(),
        ),
        (
            "plan.md".to_string(),
            PLAN.replace("the team has it", "the team moved it")
                .into_bytes(),
        ),
    ]));
    // Armed after the engine's own pull (probe 1) and before the staged
    // share's inline pull, which is the probe `PinnedHead` screens.
    assert_eq!(
        mock.branch_head_calls(),
        0,
        "nothing has probed this branch yet, so probe 1 is the share's own pull"
    );
    mock.move_branch_after_head_probes(1, "main", &moved);
    let err = f
        .engine
        .origin_share(
            "team",
            None,
            None,
            None,
            None,
            ShareActor::Account("alice".to_string()),
        )
        .await
        .unwrap_err();
    // The words unique to `SHARE_HEAD_MOVED` (the constant itself is
    // `pub(crate)`, so it cannot be named from here): the remote crate's
    // `NotFastForward` text carries "moved while this share was prepared" too,
    // and that one would mean the refusal came a whole layer later.
    assert!(
        err.to_string().contains("the team's copy moved"),
        "the pinned head refused this, not the branch write: {err}"
    );
    assert_eq!(
        mock.calls()
            .iter()
            .filter(|c| c.starts_with("update_branch:main:"))
            .count(),
        0,
        "the refusal comes from the pull, ahead of any branch write: {:?}",
        mock.calls()
    );
}

/// A policy change in a reviewing domain lands in the acting actor's draft
/// of the MANIFEST; the folder is byte-stable and the domain still shares as
/// a proposal until that draft lands.
#[tokio::test]
async fn setting_a_policy_in_a_reviewing_domain_is_a_draft_of_the_manifest() {
    let f = reviewed_origin_fixture().await;
    let before = std::fs::read_to_string(f.domain_root("team").join("MANIFEST.md")).unwrap();
    let out = f
        .engine
        .set_manifest_policies(
            "team",
            &[("sharing".to_string(), "direct".to_string())],
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(out["draft"], true, "{out}");
    assert!(
        out["markdown"]
            .as_str()
            .unwrap()
            .contains("\nsharing: direct\n"),
        "{out}"
    );
    assert_eq!(
        std::fs::read_to_string(f.domain_root("team").join("MANIFEST.md")).unwrap(),
        before
    );
    f.draft("team", "owner", "plan.md", ALICE_DRAFT).await;
    let plan = f
        .engine
        .origin_share_preview(
            "team",
            None,
            None,
            None,
            ShareActor::Owner,
            crystalline_service::engine::PreviewCredential::ActingIdentity,
        )
        .await
        .unwrap();
    assert_eq!(
        plan["sharing"], "proposal",
        "the folder's MANIFEST decides: {plan}"
    );
    assert_eq!(plan["action"], "create");
    assert!(
        plan["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["path"] == "MANIFEST.md"),
        "the draft MANIFEST is what the share carries: {plan}"
    );
}

/// A section edit of the MANIFEST in a reviewing domain lands in the actor's
/// draft, and its receipt reports what any other landing reports: the heading
/// it dropped, and what the MANIFEST rules find in the draft's text. A draft
/// is a proposal about the domain's routing, and the agent writing it is the
/// one to hear that the proposal would break it.
#[tokio::test]
async fn a_draft_manifest_edit_reports_the_dropped_heading_and_the_findings() {
    let f = review_fixture().await;
    let alice = account("alice");
    let receipt = f
        .engine
        .edit_engram_as(
            &EditParams {
                identifier: "manifest".to_string(),
                domain: "team".to_string(),
                operation: "replace_section".to_string(),
                section: Some("## When to Use".to_string()),
                content: Some("## When to Use\n".to_string()),
                ..EditParams::default()
            },
            Some("claude-code/2.0-for-alice"),
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(receipt["draft"], true, "{receipt}");
    assert_eq!(receipt["heading_stripped"], "## When to Use", "{receipt}");
    assert!(
        receipt["manifest_findings"]
            .as_array()
            .is_some_and(|findings| findings.iter().any(|f| f["code"] == "M004")),
        "{receipt}"
    );
    // The folder still says what the team reviewed.
    assert_eq!(
        std::fs::read_to_string(f.root.join("team/MANIFEST.md")).unwrap(),
        MANIFEST
    );
}

/// A full rename of a reviewing domain writes the new `domain_name` into the
/// renaming actor's draft of the MANIFEST, which counts as written: the
/// report says it is a draft, the rename goes on, and the folder still says
/// what the team reviewed.
#[tokio::test]
async fn a_full_rename_of_a_reviewing_domain_writes_the_manifest_as_a_draft() {
    let f = review_fixture().await;
    let report = f
        .engine
        .rename_domain("team", "platform", false, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(report["domain"], "platform", "{report}");
    assert_eq!(report["manifest_written"], true, "{report}");
    assert_eq!(report["manifest_draft"], true, "{report}");
    assert_eq!(
        std::fs::read_to_string(f.root.join("team/MANIFEST.md")).unwrap(),
        MANIFEST,
        "the folder is untouched"
    );
    let held = f.held("platform", "owner").await;
    let draft = held
        .iter()
        .find(|(path, _, _)| path == "MANIFEST.md")
        .unwrap_or_else(|| panic!("the owner holds a MANIFEST draft: {held:?}"));
    assert!(draft.1.contains("domain_name: platform"), "{}", draft.1);
    let cfg: GlobalConfig =
        crystalline_core::config::load_yaml(&f.root.join("config.yaml")).unwrap();
    assert!(cfg.domains.contains_key("platform"), "{:?}", cfg.domains);
    assert!(!cfg.domains.contains_key("team"));
}

/// A draft's reference that an index upgrade unbound is bound again by the
/// engine's startup pass, in the drafting actor's own view: `[[typo:Plan]]`
/// names no domain, so it reads the whole bracket text at home, and only
/// alice's own draft carries that title. A pass against the base alone would
/// leave it pending. The upgrade is stood in for by the reset that unbinds
/// every reference spelled `typo`.
#[tokio::test]
async fn the_startup_pass_binds_a_drafts_reference_in_its_actors_view() {
    let f = review_fixture().await;
    const COLON: &str = "---\ntype: engram\ntitle: typo:Plan\npermalink: typo-plan\ntags:\n  - team\nstatus: draft\nrecorded_at: 2026-01-03\n---\n\n# typo:Plan\n\n- [idea] a colon title only alice has #team\n";
    const SRC: &str = "---\ntype: engram\ntitle: Src\npermalink: src\ntags:\n  - team\nstatus: draft\nrecorded_at: 2026-01-03\n---\n\n# Src\n\n- relates_to [[typo:Plan]]\n";
    let (colon, src) = {
        let store = f.store.lock().await;
        let id = f.domain_id(&*store, "team").await;
        let colon = store
            .upsert_overlay(id, "alice", &record(COLON, "typo-plan.md"))
            .await
            .unwrap();
        let src = store
            .upsert_overlay(id, "alice", &record(SRC, "src.md"))
            .await
            .unwrap();
        store.reresolve_actor_references(id, "alice").await.unwrap();
        (colon, src)
    };
    async fn bound(store: &dyn Store, src: crystalline_index::EngramId) -> bool {
        let refs = store.outbound_refs(src, None).await.unwrap();
        assert_eq!(refs.len(), 1, "{refs:?}");
        refs[0].resolved
    }
    assert!(
        bound(&*f.store.lock().await, src).await,
        "bound to alice's draft"
    );

    let unbound = f
        .store
        .lock()
        .await
        .reset_references_to_spellings(&["typo".to_string()])
        .await
        .unwrap();
    assert_eq!(unbound, 1);
    assert!(!bound(&*f.store.lock().await, src).await);

    f.engine.settle_after_initial_sync().await;
    let store = f.store.lock().await;
    assert!(bound(&*store, src).await, "bound again without a write");
    let slice = store.neighbors(&[src], 1, Some("alice")).await.unwrap();
    assert!(
        slice.nodes.iter().any(|n| n.id == colon),
        "to alice's own draft: {slice:?}"
    );
}

/// A team domain's discard is a feed point run on somebody's behalf: the
/// restored engram is announced once, under the discarding account's name,
/// and never under nobody's. Catches the discard's targeted sync announcing
/// with the watcher's empty label.
#[tokio::test]
async fn a_team_discard_announces_the_restored_engram_under_the_discarding_account() {
    let f = origin_fixture().await;
    let root = f.domain_root("team");
    f.snapshot_origin("team");
    for rel in ["MANIFEST.md", "plan.md"] {
        crystalline_remote::state::write_base_file(
            &f.origins.join("team"),
            rel,
            &std::fs::read(root.join(rel)).unwrap(),
        )
        .unwrap();
    }
    std::fs::write(root.join("plan.md"), ALICE_DRAFT).unwrap();
    f.engine.sync(None).await.unwrap();
    let mut rx = f.engine.changes().subscribe();
    let report = f
        .engine
        .discard_local_changes(
            "team",
            &[DiscardTarget {
                path: "plan.md".to_string(),
                sha256: Some(crate::support::sha256_hex(ALICE_DRAFT.as_bytes())),
            }],
            &ShareActor::Account("ada".to_string()),
        )
        .await
        .unwrap();
    assert_eq!(
        report["restored"],
        serde_json::json!(["plan.md"]),
        "{report}"
    );
    let heard = rx.try_recv().expect("the restore announced");
    match &heard.change {
        crystalline_service::changes::Change::Engram(change) => {
            assert_eq!(
                (change.domain.as_str(), change.path.as_str()),
                ("team", "plan.md")
            );
            assert_eq!(
                change.kind,
                crystalline_service::changes::ChangeKind::Modified
            );
            assert_eq!(change.actor.as_deref(), Some("ada"));
            assert_eq!(
                change.checksum.as_deref(),
                Some(crate::support::sha256_hex(PLAN.as_bytes()).as_str())
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(rx.try_recv().is_err(), "once");
}

/// Issue 113, Jordi's ruling: a share preview on a review-mode domain moves
/// no pull request and deletes no branch, even when its pull consumes a
/// merge. The share or the next sync does that.
#[tokio::test]
async fn a_review_mode_share_preview_does_no_branch_cleanup() {
    use crystalline_remote::provider::{OriginSpec, ProposalRequest, ProposalState, Provider};
    let f = reviewed_origin_fixture().await;
    let forge = f.forge.clone().expect("the origin fixture carries a forge");
    // The origin `build_fixture` registers (`overlay_domains.rs:200-202`).
    let spec = OriginSpec {
        repo: "acme/team".to_string(),
        subpath: None,
        branch: "main".to_string(),
    };
    f.draft("team", "owner", "plan.md", ALICE_DRAFT).await;
    let share = f
        .engine
        .origin_share("team", None, None, None, None, ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(share["outcome"], "proposed", "{share}");
    let number = share["number"].as_u64().unwrap();
    let branch = share["branch"].as_str().unwrap().to_string();
    // Somebody bases a pull request of their own on the share branch.
    let head = forge.branch_commit(&branch).unwrap();
    Provider::create_branch(&*forge, &spec, "big-change", &head)
        .await
        .unwrap();
    let hand = Provider::create_proposal(
        &*forge,
        &spec,
        &ProposalRequest {
            title: "by hand".to_string(),
            body: String::new(),
            branch: "big-change".to_string(),
            base_branch: branch.clone(),
        },
    )
    .await
    .unwrap()
    .number;
    // The share merges.
    forge.set_branch("main", &head);
    forge.set_proposal_state(number, ProposalState::Merged);

    let before = forge.calls().len();
    f.engine
        .origin_share_preview(
            "team",
            None,
            None,
            None,
            ShareActor::Owner,
            crystalline_service::engine::PreviewCredential::ActingIdentity,
        )
        .await
        .unwrap();
    let delta = forge.calls().split_off(before);
    assert!(
        !delta
            .iter()
            .any(|c| c.starts_with("delete_branch") || c.starts_with("update_proposal")),
        "{delta:?}"
    );
    assert_eq!(forge.proposal_base(hand).as_deref(), Some(branch.as_str()));

    f.engine
        .origin_update(Some("team"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(forge.proposal_base(hand).as_deref(), Some("main"));
    assert!(forge.calls().contains(&format!("delete_branch:{branch}")));
}

/// Item 3: a review-mode share runs the branch cleanup once, in the pull
/// `ops::propose` makes, and never a second time in the staging pull before
/// it. The queued branch stays kept by a backport opened from it, so every
/// pass that runs lists the open pull requests: one listing is one pass.
#[tokio::test]
async fn a_review_mode_share_lists_the_open_pull_requests_once() {
    use crystalline_remote::provider::{OriginSpec, ProposalRequest, ProposalState, Provider};
    const LATER: &str = "---\ntype: engram\ntitle: Later\npermalink: later\ntags:\n  - team\nstatus: draft\nrecorded_at: 2026-01-03\n---\n\n# Later\n\n- [decision] a second change #team\n";
    let f = reviewed_origin_fixture().await;
    let forge = f.forge.clone().expect("the origin fixture carries a forge");
    let spec = OriginSpec {
        repo: "acme/team".to_string(),
        subpath: None,
        branch: "main".to_string(),
    };
    f.draft("team", "owner", "plan.md", ALICE_DRAFT).await;
    let share = f
        .engine
        .origin_share("team", None, None, None, None, ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(share["outcome"], "proposed", "{share}");
    let number = share["number"].as_u64().unwrap();
    let branch = share["branch"].as_str().unwrap().to_string();
    // A backport opened from the share branch keeps it once the share merges.
    Provider::create_proposal(
        &*forge,
        &spec,
        &ProposalRequest {
            title: "backport".to_string(),
            body: String::new(),
            branch: branch.clone(),
            base_branch: "release-1.2".to_string(),
        },
    )
    .await
    .unwrap();
    let head = forge.branch_commit(&branch).unwrap();
    forge.set_branch("main", &head);
    forge.set_proposal_state(number, ProposalState::Merged);
    // A sync consumes the merge and queues the branch, kept by the backport.
    f.engine
        .origin_update(Some("team"), &Scope::Unrestricted)
        .await
        .unwrap();
    f.draft("team", "owner", "later.md", LATER).await;

    let before = forge.calls().len();
    let second = f
        .engine
        .origin_share("team", None, None, None, None, ShareActor::Owner)
        .await
        .unwrap();
    assert_eq!(second["outcome"], "proposed", "{second}");
    let delta = forge.calls().split_off(before);
    assert_eq!(
        delta
            .iter()
            .filter(|call| *call == "list_open_proposals")
            .count(),
        1,
        "{delta:?}"
    );
    assert!(
        !delta.contains(&format!("delete_branch:{branch}")),
        "the backport keeps it: {delta:?}"
    );
}

/// The remote `origin_changes` runs as the account whose token asked: each
/// member reads exactly their own drafts of the reviewing domain, and a
/// request answered as the machine owner would list neither.
#[tokio::test]
async fn the_remote_origin_changes_run_as_the_calling_account() {
    let f = build_fixture(MANIFEST, true, true, None, true, true).await;
    let auth = Arc::new(AuthStore::open(&f.root.join("web-auth.db")).await.unwrap());
    let router = http_router(
        f.engine.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        &[],
        auth.clone(),
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    for who in ["alice", "bob"] {
        auth.add_user(who, who, None, Role::Editor, "pw1234567890")
            .await
            .unwrap();
    }
    f.draft("team", "alice", "plan.md", ALICE_DRAFT).await;
    f.draft("team", "bob", "bob.md", ALICE_NEW).await;

    let ask = |who: &'static str, body: serde_json::Value| {
        let auth = auth.clone();
        async move {
            let token = auth.issue_mcp_token(who, "t").await.unwrap().token;
            reqwest::Client::new()
                .post(format!("http://{addr}/api/v1/ctl"))
                .bearer_auth(token)
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    let changes = serde_json::json!({ "v": 1, "cmd": "origin_changes", "domain": "team" });
    let alice = ask("alice", changes.clone()).await;
    assert_eq!(alice["ok"], true, "{alice}");
    assert_eq!(
        alice["data"]["changes"].as_array().unwrap().len(),
        1,
        "{alice}"
    );
    assert_eq!(alice["data"]["changes"][0]["path"], "plan.md", "{alice}");
    let bob = ask("bob", changes).await;
    assert_eq!(bob["data"]["changes"].as_array().unwrap().len(), 1, "{bob}");
    assert_eq!(bob["data"]["changes"][0]["path"], "bob.md", "{bob}");

    let status = ask(
        "alice",
        serde_json::json!({ "v": 1, "cmd": "origin_status", "domain": "team" }),
    )
    .await;
    assert_eq!(status["ok"], true, "{status}");
}

/// The remote `origin_status` runs under the account's scope: for a domain
/// the account cannot see it answers exactly as for a domain nobody
/// registered, and the all-domains form never lists it.
#[tokio::test]
async fn the_remote_origin_status_hides_a_domain_the_account_cannot_see() {
    let f = build_fixture(MANIFEST, true, true, None, true, true).await;
    let auth = Arc::new(AuthStore::open(&f.root.join("web-auth.db")).await.unwrap());
    let router = http_router(
        f.engine.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        &[],
        auth.clone(),
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    for who in ["alice", "bob"] {
        auth.add_user(who, who, None, Role::Editor, "pw1234567890")
            .await
            .unwrap();
    }
    auth.set_domain_visibility("team", true, "alice")
        .await
        .unwrap();
    let token = auth.issue_mcp_token("bob", "t").await.unwrap().token;
    let ask = |body: serde_json::Value| {
        let token = token.clone();
        async move {
            reqwest::Client::new()
                .post(format!("http://{addr}/api/v1/ctl"))
                .bearer_auth(token)
                .json(&body)
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    let hidden = ask(serde_json::json!({ "v": 1, "cmd": "origin_status", "domain": "team" })).await;
    let unknown =
        ask(serde_json::json!({ "v": 1, "cmd": "origin_status", "domain": "nosuch" })).await;
    assert_eq!(hidden["ok"], false, "{hidden}");
    assert_eq!(
        hidden.to_string().replace("team", "X"),
        unknown.to_string().replace("nosuch", "X"),
        "a private domain answers like one nobody registered"
    );
    let all = ask(serde_json::json!({ "v": 1, "cmd": "origin_status" })).await;
    assert!(!all.to_string().contains("team"), "{all}");
}

/// The close-folder hint reads the writer's own view of a reviewing domain:
/// another account's drafts in `atlas` are not folders this writer can
/// see, so their `atlas-work` write carries no hint, while the author of
/// those drafts is told.
#[tokio::test]
async fn the_close_folder_hint_never_sees_another_accounts_drafts() {
    let f = review_fixture().await;
    let alice = account("alice");
    let bob = account("bob");
    let in_folder = |folder: &str, title: &str| WriteParams {
        folder: Some(folder.to_string()),
        ..write_params("team", title, "A fact about the topic.")
    };
    for title in ["Roadmap", "Budget"] {
        let receipt = f
            .engine
            .write_engram_as(&in_folder("atlas", title), None, &alice)
            .await
            .unwrap();
        assert_eq!(receipt["draft"], serde_json::json!(true), "{receipt}");
    }

    let bobs = f
        .engine
        .write_engram_as(&in_folder("atlas-work", "Standup"), None, &bob)
        .await
        .unwrap();
    let probe = Engine::close_folder_probe(&bobs);
    let found = f.engine.close_folders_for(probe.as_ref(), &bob).await;
    assert!(found.is_empty(), "bob cannot see alice's drafts: {found:?}");

    let alices = f
        .engine
        .write_engram_as(&in_folder("atlas-work", "Retro"), None, &alice)
        .await
        .unwrap();
    let probe = Engine::close_folder_probe(&alices);
    let found = f.engine.close_folders_for(probe.as_ref(), &alice).await;
    assert_eq!(found.len(), 1, "alice sees her own drafts: {found:?}");
    assert_eq!(found[0].folder, "atlas");
    assert_eq!(found[0].engrams, 2);
}

/// An edit joined into somebody's draft by its share-link lands at the one
/// page the link was minted on. So a joined `remove V112` takes back that
/// page's entries alone and never reaches the owner's other pages, even ones
/// holding the same folder pair's acknowledgment.
#[tokio::test]
async fn a_joined_remove_v112_stays_on_the_joined_page() {
    let f = review_fixture().await;
    let alice = account("alice");
    let bob = account("bob");
    let draft = |folder: &str, title: &str| WriteParams {
        folder: Some(folder.to_string()),
        ..write_params(
            "team",
            title,
            "A fact about the topic.\n\n- [fact] one\n- [fact] two",
        )
    };
    let ack = |identifier: &str, value: &str| EditParams {
        identifier: identifier.to_string(),
        domain: "team".to_string(),
        operation: "set_frontmatter".to_string(),
        key: Some("evolve_ack".to_string()),
        value: Some(value.to_string()),
        ..EditParams::default()
    };
    for title in ["A", "B", "C"] {
        f.engine
            .write_engram_as(&draft("meetings", title), None, &alice)
            .await
            .unwrap();
    }
    f.engine
        .write_engram_as(&draft("meeting", "Kickoff"), None, &alice)
        .await
        .unwrap();
    let first = f
        .engine
        .edit_engram_as(
            &ack("meeting/kickoff", "V112 not the same topic"),
            None,
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(first["evolve_ack"]["scope"], "meeting, meetings", "{first}");
    f.engine
        .write_engram_as(&draft("meeting", "Agenda"), None, &alice)
        .await
        .unwrap();
    f.engine
        .edit_engram_as(&ack("meeting/agenda", "V112 still not"), None, &alice)
        .await
        .unwrap();

    let join = crystalline_service::Join {
        account: "bob".to_string(),
        holder: crystalline_service::Holder::Process(1),
        domain: "team".to_string(),
        path: "meeting/agenda.md".to_string(),
        owner: "alice".to_string(),
        expires_at: None,
    };
    let receipt = f
        .engine
        .edit_engram_joined(
            &ack("meeting/agenda", "remove V112"),
            None,
            &bob,
            Some(&join),
        )
        .await
        .unwrap();
    assert_eq!(receipt["evolve_ack_removed"], "V112", "{receipt}");
    assert!(
        receipt.get("evolve_ack_removed_from").is_none(),
        "{receipt}"
    );
    let kickoff = f
        .engine
        .read_engram(
            &ReadParams {
                identifier: "meeting/kickoff".to_string(),
                domain: Some("team".to_string()),
                share_link: None,
                include_images: None,
            },
            &alice,
        )
        .await
        .unwrap();
    // One entry, which the frontmatter writes as a single mapping.
    let entry = &kickoff["frontmatter"]["extra"]["evolve_ack"];
    assert!(
        entry.is_object(),
        "alice's other page keeps its one entry: {kickoff}"
    );
    assert_eq!(entry["rule"], "V112", "{kickoff}");
    assert_eq!(entry["scope"], "meeting, meetings", "{kickoff}");
}

/// The take-back on the other engrams is best effort: one holder whose
/// rewrite fails is named with the reason, and the next one is still cleared.
/// The draft arm's seam fails before it writes, so the failed holder really
/// keeps its entry here; a failure after a file was written is
/// `a_holder_written_before_its_error_is_named_as_maybe_taken_back`.
#[tokio::test]
async fn a_failed_holder_is_named_and_the_take_back_goes_on() {
    let f = review_fixture().await;
    let alice = account("alice");
    let draft = |folder: &str, title: &str| WriteParams {
        folder: Some(folder.to_string()),
        ..write_params(
            "team",
            title,
            "A fact about the topic.\n\n- [fact] one\n- [fact] two",
        )
    };
    let ack = |identifier: &str, value: &str| EditParams {
        identifier: identifier.to_string(),
        domain: "team".to_string(),
        operation: "set_frontmatter".to_string(),
        key: Some("evolve_ack".to_string()),
        value: Some(value.to_string()),
        ..EditParams::default()
    };
    for title in ["A", "B", "C", "D"] {
        f.engine
            .write_engram_as(&draft("meetings", title), None, &alice)
            .await
            .unwrap();
    }
    // Each new engram sorts first, so each is the anchor when it is
    // acknowledged: kickoff, then intro, hold the pair; agenda holds nothing.
    for (title, permalink) in [("Kickoff", "meeting/kickoff"), ("Intro", "meeting/intro")] {
        f.engine
            .write_engram_as(&draft("meeting", title), None, &alice)
            .await
            .unwrap();
        let receipt = f
            .engine
            .edit_engram_as(&ack(permalink, "V112 not the same topic"), None, &alice)
            .await
            .unwrap();
        assert_eq!(
            receipt["evolve_ack"]["scope"], "meeting, meetings",
            "{receipt}"
        );
    }
    f.engine
        .write_engram_as(&draft("meeting", "Agenda"), None, &alice)
        .await
        .unwrap();

    // The first holder's rewrite fails; the second still goes.
    f.engine.fail_next_source_edit();
    let receipt = f
        .engine
        .edit_engram_as(&ack("meeting/agenda", "remove V112"), None, &alice)
        .await
        .unwrap();
    assert_eq!(
        receipt["evolve_ack_removed_from"],
        serde_json::json!(["meeting/kickoff"]),
        "{receipt}"
    );
    let failed = &receipt["evolve_ack_not_removed_from"];
    assert_eq!(failed[0]["permalink"], "meeting/intro", "{receipt}");
    assert!(
        failed[0]["reason"].as_str().unwrap().contains("test seam"),
        "{receipt}"
    );
    let intro = f
        .engine
        .read_engram(
            &ReadParams {
                identifier: "meeting/intro".to_string(),
                domain: Some("team".to_string()),
                share_link: None,
                include_images: None,
            },
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(
        intro["frontmatter"]["extra"]["evolve_ack"]["scope"], "meeting, meetings",
        "the failed holder keeps its entry: {intro}"
    );
}

/// The wait for the store has a ceiling of its own, the neighbours advisory's
/// two seconds plus 250 ms: a probe stuck behind a holder that does not let go
/// gives up with no hint rather than holding the write's answer for as long as
/// the holder takes.
#[tokio::test]
async fn the_close_folder_probe_gives_up_on_a_store_held_past_its_ceiling() {
    let f = fixture().await;
    let alice = account("alice");
    let in_folder = |folder: &str, title: &str| WriteParams {
        folder: Some(folder.to_string()),
        ..write_params("team", title, "A fact about the topic.")
    };
    for title in ["Roadmap", "Budget"] {
        f.engine
            .write_engram_as(&in_folder("atlas", title), None, &alice)
            .await
            .unwrap();
    }
    let receipt = f
        .engine
        .write_engram_as(&in_folder("atlas-work", "Standup"), None, &alice)
        .await
        .unwrap();
    let probe = Engine::close_folder_probe(&receipt);

    let ceiling =
        crystalline_service::similar::SIMILAR_TIMEOUT + std::time::Duration::from_millis(250);
    let store = f.engine.store();
    let held = store.lock().await;
    let started = std::time::Instant::now();
    let (found, ()) = tokio::join!(
        async {
            let found = f.engine.close_folders_for(probe.as_ref(), &alice).await;
            let waited = started.elapsed();
            assert!(
                waited < ceiling + std::time::Duration::from_millis(400),
                "the probe answered after {waited:?}, past its {ceiling:?} ceiling"
            );
            found
        },
        async move {
            tokio::time::sleep(ceiling + std::time::Duration::from_millis(1500)).await;
            drop(held);
        },
    );
    assert!(found.is_empty(), "no hint past the ceiling: {found:?}");
    let mut receipt = receipt;
    Engine::attach_close_folders(&mut receipt, &found);
    assert!(receipt.get("close_folders").is_none(), "{receipt}");
}

/// A probe queued behind a neighbours advisory that used its whole two
/// seconds still gets the store when the advisory lets go: the probe's ceiling
/// is a little longer than the advisory's, so a tie does not lose the hint.
#[tokio::test]
async fn the_close_folder_probe_outwaits_an_advisory_that_used_its_whole_budget() {
    let f = fixture().await;
    let alice = account("alice");
    let in_folder = |folder: &str, title: &str| WriteParams {
        folder: Some(folder.to_string()),
        ..write_params("team", title, "A fact about the topic.")
    };
    for title in ["Roadmap", "Budget"] {
        f.engine
            .write_engram_as(&in_folder("atlas", title), None, &alice)
            .await
            .unwrap();
    }
    let receipt = f
        .engine
        .write_engram_as(&in_folder("atlas-work", "Standup"), None, &alice)
        .await
        .unwrap();
    let probe = Engine::close_folder_probe(&receipt);

    let store = f.engine.store();
    let held = store.lock().await;
    let (found, ()) = tokio::join!(
        f.engine.close_folders_for(probe.as_ref(), &alice),
        async move {
            tokio::time::sleep(crystalline_service::similar::SIMILAR_TIMEOUT).await;
            drop(held);
        },
    );
    assert_eq!(found.len(), 1, "the hint survives the tie: {found:?}");
    assert_eq!(found[0].folder, "atlas");
}

/// The close-folder probe's 500 ms budget is for its own queries, not for the
/// wait on the store lock: a probe queued behind a slow neighbours advisory, a
/// sync or any other holder still answers once it gets the store.
#[tokio::test]
async fn the_close_folder_budget_starts_once_the_store_lock_is_held() {
    let f = fixture().await;
    let alice = account("alice");
    let in_folder = |folder: &str, title: &str| WriteParams {
        folder: Some(folder.to_string()),
        ..write_params("team", title, "A fact about the topic.")
    };
    for title in ["Roadmap", "Budget"] {
        f.engine
            .write_engram_as(&in_folder("atlas", title), None, &alice)
            .await
            .unwrap();
    }
    let receipt = f
        .engine
        .write_engram_as(&in_folder("atlas-work", "Standup"), None, &alice)
        .await
        .unwrap();
    let probe = Engine::close_folder_probe(&receipt);

    let store = f.engine.store();
    let held = store.lock().await;
    let (found, ()) = tokio::join!(
        f.engine.close_folders_for(probe.as_ref(), &alice),
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            drop(held);
        },
    );
    assert_eq!(
        found.len(),
        1,
        "700 ms waiting for the lock is not the probe's budget: {found:?}"
    );
    assert_eq!(found[0].folder, "atlas");
}

/// **Two create-only uploads of one path by one actor: exactly one lands.**
///
/// In review mode the bytes go to the actor's files overlay, not through the
/// folder's write path, so the overlay check and write need their own
/// per-file lock. Two tabs of one account race on 50 fresh paths; each path
/// answers one Ok and one create-only refusal, and the stored bytes are the
/// winner's.
///
/// Each path stands in a folder of its own, because the first upload makes the
/// folder while it holds the lock, and a second one asking for the lock in that
/// moment has to get the same lock. The second upload starts a little later
/// each round, spun rather than slept since a timer is too coarse on Windows,
/// so the rounds sweep across that moment on a fast disk and a slow one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_create_only_overlay_uploads_of_one_path_land_once() {
    use crystalline_service::EngineError;
    use crystalline_service::engine::ASSET_EXISTS;
    let f = review_fixture().await;
    for i in 0..50u64 {
        let path = format!("assets/race-{i}/x.png");
        let write = |bytes: &'static [u8], head_start: std::time::Duration| {
            let (engine, path) = (f.engine.clone(), path.clone());
            tokio::spawn(async move {
                let start = std::time::Instant::now();
                while start.elapsed() < head_start {
                    std::hint::spin_loop();
                }
                engine
                    .attachment_write_joined(
                        "team",
                        &path,
                        bytes.to_vec(),
                        &scope_of("alice"),
                        None,
                        true,
                    )
                    .await
            })
        };
        let later = std::time::Duration::from_micros(i * 40);
        let (a, b) = tokio::join!(
            write(b"first", std::time::Duration::ZERO),
            write(b"second", later)
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        let winner: &[u8] = match (&a, &b) {
            (Ok(_), Err(EngineError::Conflict(text))) if text.ends_with(ASSET_EXISTS) => b"first",
            (Err(EngineError::Conflict(text)), Ok(_)) if text.ends_with(ASSET_EXISTS) => b"second",
            _ => panic!("{path}: exactly one lands: {a:?} / {b:?}"),
        };
        let (bytes, _) = f
            .engine
            .attachment_read_as("team", &path, &scope_of("alice"))
            .await
            .unwrap();
        assert_eq!(bytes, winner, "{path}");
    }
}

/// **In review mode the same bytes again are unchanged, as this actor sees
/// the domain.** Their own draft file is not written again and stays a
/// draft; a reviewed file with the same bytes gets no draft copy at all;
/// other bytes are still refused; and after this actor deleted the reviewed
/// file, the same bytes are a real upload again.
#[tokio::test]
async fn an_overlay_upload_of_the_bytes_the_view_shows_is_unchanged() {
    use crystalline_service::EngineError;
    use crystalline_service::engine::ASSET_EXISTS;
    let f = review_fixture().await;
    let up = |path: &'static str, bytes: &'static [u8], create_only: bool| {
        let engine = f.engine.clone();
        async move {
            engine
                .attachment_write_joined(
                    "team",
                    path,
                    bytes.to_vec(),
                    &scope_of("alice"),
                    None,
                    create_only,
                )
                .await
        }
    };

    // Her own draft file.
    let first = up("assets/own.png", b"own bytes", true).await.unwrap();
    assert!(first.draft && first.created && !first.unchanged);
    let own = f.state.join("overlays/team/alice/files/assets/own.png");
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    std::fs::File::options()
        .write(true)
        .open(&own)
        .unwrap()
        .set_modified(past)
        .unwrap();
    for create_only in [true, false] {
        let again = up("assets/own.png", b"own bytes", create_only)
            .await
            .unwrap();
        assert!(again.unchanged && again.draft && !again.created);
        assert_eq!(again.row.sha256, first.row.sha256);
        assert_eq!(
            std::fs::metadata(&own).unwrap().modified().unwrap(),
            past,
            "create_only {create_only}: not written again"
        );
    }
    let err = up("assets/own.png", b"other bytes", true)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, EngineError::Conflict(text) if text.ends_with(ASSET_EXISTS)),
        "{err:?}"
    );

    // A reviewed file with the same bytes: no draft copy.
    let assets = f.domain_root("team").join("assets");
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(assets.join("base.png"), b"base bytes").unwrap();
    f.engine.sync(None).await.unwrap();
    let base = up("assets/base.png", b"base bytes", true).await.unwrap();
    assert!(base.unchanged && !base.draft && !base.created, "{base:?}");
    let copy = f.state.join("overlays/team/alice/files/assets/base.png");
    assert!(!copy.exists(), "no draft copy of a reviewed file");

    // Deleted in her view: the same bytes are a real upload again.
    f.engine
        .attachment_delete_as("team", "assets/base.png", &scope_of("alice"))
        .await
        .unwrap();
    let back = up("assets/base.png", b"base bytes", true).await.unwrap();
    assert!(back.draft && back.created && !back.unchanged, "{back:?}");
    assert_eq!(std::fs::read(&copy).unwrap(), b"base bytes");
}

fn alice() -> Scope {
    Scope::User {
        account: "alice".to_string(),
        admin: false,
    }
}

/// An engram whose file is gone from this disk (deleted by hand, not synced
/// yet) in a domain that reviews changes: a signed-in reader still gets its
/// body, as before, and an evolve sweep over the domain still answers. Only
/// a write that would start a draft from that body is refused (see below).
#[tokio::test]
async fn a_review_read_of_an_engram_whose_file_is_missing_answers_the_body() {
    let f = review_fixture().await;
    std::fs::remove_file(f.domain_root("team").join("plan.md")).unwrap();
    let read = f
        .engine
        .read_engram(
            &ReadParams {
                identifier: "plan".to_string(),
                domain: Some("team".to_string()),
                share_link: None,
                include_images: None,
            },
            &alice(),
        )
        .await
        .unwrap();
    assert!(
        read["content"]
            .as_str()
            .unwrap_or_default()
            .contains("as the team has it"),
        "{read}"
    );
    let swept = f
        .engine
        .evolve_engrams(
            &crystalline_service::params::EvolveParams {
                domains: vec!["team".to_string()],
                ..Default::default()
            },
            &alice(),
        )
        .await;
    assert!(swept.is_ok(), "{swept:?}");
}

/// The same read over the JSON API and over MCP, as a signed-in account in a
/// domain that reviews changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_read_of_a_missing_file_answers_the_body_over_rest_and_mcp() {
    let (f, addr, auth) = served_review_instance().await;
    auth.add_user("alice", "alice", None, Role::Editor, "pw1234567890")
        .await
        .unwrap();
    std::fs::remove_file(f.domain_root("team").join("plan.md")).unwrap();

    let session = crate::support::McpTestSession::open(
        &addr,
        Some(&auth.issue_mcp_token("alice", "t").await.unwrap().token),
    )
    .await;
    let read = session
        .call_tool(
            "read_engram",
            serde_json::json!({ "identifier": "plan", "domain": "team" }),
        )
        .await;
    assert!(read.contains("as the team has it"), "{read}");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let login = client
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&serde_json::json!({ "name": "alice", "password": "pw1234567890" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let cookie = login
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|v| v.split(';').next()?.strip_prefix("fluid_session="))
        .unwrap()
        .to_string();
    let resp = client
        .get(format!("http://{addr}/api/v1/domains/team/engrams/plan"))
        .header("cookie", format!("fluid_session={cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(body.contains("as the team has it"), "{body}");
}

/// Every write that would start a draft from the base reads the base
/// first, and with the file gone from this disk the base it would read is
/// the body alone. An edit, a save of what was read and a move are each
/// refused with the way out, and no draft of either path is written.
#[tokio::test]
async fn no_draft_write_starts_from_the_body_of_a_missing_file() {
    let f = review_fixture().await;
    std::fs::remove_file(f.domain_root("team").join("plan.md")).unwrap();
    let read = f
        .engine
        .read_engram(
            &ReadParams {
                identifier: "plan".to_string(),
                domain: Some("team".to_string()),
                share_link: None,
                include_images: None,
            },
            &alice(),
        )
        .await
        .unwrap();
    let body = read["content"].as_str().unwrap().to_string();
    let refusals = [
        f.engine
            .edit_engram_as(
                &EditParams {
                    identifier: "plan".into(),
                    domain: "team".into(),
                    operation: "append".into(),
                    content: Some("alice adds a line".into()),
                    ..Default::default()
                },
                None,
                &alice(),
            )
            .await
            .map(|_| ()),
        f.engine
            .save_engram(
                &crystalline_service::params::SaveParams {
                    domain: "team".into(),
                    identifier: "plan".into(),
                    // A whole document, as an editor would send it; the
                    // token is the one the read handed out.
                    content: format!("{PLAN}\nalice saves a line\n"),
                    expected_checksum: crate::support::sha256_hex(body.as_bytes()),
                },
                &alice(),
            )
            .await
            .map(|_| ()),
        f.engine
            .move_engram(
                &serde_json::from_value(serde_json::json!({
                    "identifier": "plan",
                    "domain": "team",
                    "destination": "plans/plan",
                }))
                .unwrap(),
                &alice(),
            )
            .await
            .map(|_| ()),
    ];
    for refused in refusals {
        let err = refused.expect_err("no draft starts from the body alone");
        assert!(err.to_string().contains("is not on this disk"), "{err}");
    }
    let store = f.store.lock().await;
    let did = store.domain_id("team").await.unwrap().unwrap();
    for path in ["plan.md", "plans/plan.md"] {
        assert!(
            store
                .overlay_entry(did, "alice", path)
                .await
                .unwrap()
                .is_none(),
            "{path}"
        );
    }
}

/// A browse level's per-folder counts follow this reader's drafts at any
/// depth: a tombstone takes one away, a draft at a new path adds one, a draft
/// over a base row adds none. The count is what the listing of that folder
/// totals for the same reader.
#[tokio::test]
async fn a_folder_count_follows_the_readers_drafts_at_any_depth() {
    let f = reviewed_origin_fixture().await;
    let root = f.domain_root("team");
    std::fs::create_dir_all(root.join("notes/deep")).unwrap();
    for (path, permalink) in [
        ("notes/a.md", "notes/a"),
        ("notes/b.md", "notes/b"),
        ("notes/deep/c.md", "notes/deep/c"),
    ] {
        std::fs::write(
            root.join(path),
            OLD.replace("permalink: old", &format!("permalink: {permalink}")),
        )
        .unwrap();
    }
    f.engine.sync(None).await.unwrap();
    let owner = Scope::Unrestricted;
    let who = Some("claude-code/2.0");
    let counts = |browse: &serde_json::Value| browse["folder_counts"]["notes"].clone();
    let params = crystalline_service::params::BrowseParams {
        domain: "team".to_string(),
        path: None,
        depth: None,
        glob: None,
    };
    let browse = || f.engine.browse_domain(&params, &owner);
    assert_eq!(counts(&browse().await.unwrap()), serde_json::json!(3));

    // Tombstones one and two levels down, a new draft two levels down, a
    // draft over a base row.
    for identifier in ["notes/a", "notes/deep/c"] {
        f.engine
            .delete_engram_as(
                &DeleteParams {
                    identifier: identifier.to_string(),
                    domain: "team".to_string(),
                    expected_checksum: None,
                },
                who,
                &owner,
            )
            .await
            .unwrap();
    }
    f.engine
        .write_engram_as(
            &WriteParams {
                folder: Some("notes/deep".to_string()),
                ..write_params("team", "Fresh", "- [idea] only the owner has it #team")
            },
            who,
            &owner,
        )
        .await
        .unwrap();
    let checksum = f
        .engine
        .read_engram(&read("notes/b"), &owner)
        .await
        .unwrap()["checksum"]
        .as_str()
        .unwrap()
        .to_string();
    f.engine
        .save_engram(
            &crystalline_service::params::SaveParams {
                domain: "team".to_string(),
                identifier: "notes/b".to_string(),
                content: OLD
                    .replace("permalink: old", "permalink: notes/b")
                    .replace("title: Old", "title: B redrafted"),
                expected_checksum: checksum,
            },
            &owner,
        )
        .await
        .unwrap();

    assert!(
        root.join("notes/a.md").exists() && root.join("notes/deep/c.md").exists(),
        "drafts, not writes to the folder"
    );
    let level = browse().await.unwrap();
    assert_eq!(counts(&level), serde_json::json!(2), "{level}");
    let listed = f
        .engine
        .search_engrams_under(
            &crystalline_service::params::SearchParams {
                domains: vec!["team".to_string()],
                limit: Some(1),
                ..Default::default()
            },
            Some("notes"),
            crystalline_index::SearchOrder::default(),
            &owner,
        )
        .await
        .unwrap();
    assert_eq!(listed["total"], counts(&level), "{listed}");

    // Another reader holds no drafts here: their count is the base's, and
    // their listing agrees.
    let bea = account("bea");
    let theirs = f.engine.browse_domain(&params, &bea).await.unwrap();
    assert_eq!(counts(&theirs), serde_json::json!(3), "{theirs}");
    let listed = f
        .engine
        .search_engrams_under(
            &crystalline_service::params::SearchParams {
                domains: vec!["team".to_string()],
                limit: Some(1),
                ..Default::default()
            },
            Some("notes"),
            crystalline_index::SearchOrder::default(),
            &bea,
        )
        .await
        .unwrap();
    assert_eq!(listed["total"], serde_json::json!(3), "{listed}");

    // The base row under a tombstone goes away (a pull removed the file):
    // the tombstone it leaves behind takes nothing more from the folder.
    std::fs::remove_file(root.join("notes/a.md")).unwrap();
    f.engine.sync(None).await.unwrap();
    let stale = {
        let store = f.engine.store();
        let store = store.lock().await;
        let id = store.domain_id("team").await.unwrap().unwrap();
        store
            .overlay_entries(id, "owner")
            .await
            .unwrap()
            .iter()
            .any(|e| e.tombstone && e.path == "notes/a.md")
    };
    assert!(stale, "the tombstone outlives its base row");
    let level = browse().await.unwrap();
    // Base: notes/b and notes/deep/c; c tombstoned, deep/fresh drafted.
    assert_eq!(counts(&level), serde_json::json!(2), "{level}");
    let listed = f
        .engine
        .search_engrams_under(
            &crystalline_service::params::SearchParams {
                domains: vec!["team".to_string()],
                limit: Some(1),
                ..Default::default()
            },
            Some("notes"),
            crystalline_index::SearchOrder::default(),
            &owner,
        )
        .await
        .unwrap();
    assert_eq!(listed["total"], counts(&level), "{listed}");
}

// --- a removed account's drafts ---------------------------------------------------

async fn users_call(
    addr: std::net::SocketAddr,
    session: &(String, String),
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client
        .request(method, format!("http://{addr}{path}"))
        .header("cookie", format!("fluid_session={}", session.0))
        .header("x-csrf-token", &session.1);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let answer = request.send().await.unwrap();
    let status = answer.status().as_u16();
    let text = answer.text().await.unwrap_or_default();
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::Null),
    )
}

async fn sign_in(addr: std::net::SocketAddr, name: &str) -> (String, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let answer = client
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&serde_json::json!({ "name": name, "password": "pw1234567890" }))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 200, "{name} signs in");
    let cookie = answer
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|v| v.strip_prefix("fluid_session="))
        .and_then(|v| v.split(';').next())
        .unwrap()
        .to_string();
    let body: serde_json::Value = answer.json().await.unwrap();
    (cookie, body["csrf"].as_str().unwrap().to_string())
}

/// Removing an account ends the links it holds and keeps its drafts. A new
/// account under the name is refused with what to do, the way out ends the
/// drafts and is an admin's, and a name with no drafts is made as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_accounts_drafts_stay_and_only_an_admin_ends_them() {
    let (f, addr, auth) = served_review_instance().await;
    for (who, role) in [
        ("root", Role::Admin),
        ("ada", Role::Editor),
        ("bob", Role::Editor),
    ] {
        auth.add_user(who, who, None, role, "pw1234567890")
            .await
            .unwrap();
    }
    f.draft("team", "ada", "plan.md", ALICE_DRAFT).await;
    f.file("team", "ada", "assets/deck.png", DECK_PNG).await;

    // A link bob gave and ada redeemed, and one ada gave and bob redeemed.
    f.draft("team", "bob", "bobs.md", ALICE_NEW).await;
    let given_to_ada = auth
        .mint_overlay_grant("team", "bobs.md", "bob", None)
        .await
        .unwrap();
    auth.redeem_overlay_grant(&given_to_ada.token, "ada")
        .await
        .unwrap();
    let given_by_ada = auth
        .mint_overlay_grant("team", "plan.md", "ada", None)
        .await
        .unwrap();
    auth.redeem_overlay_grant(&given_by_ada.token, "bob")
        .await
        .unwrap();

    let root = sign_in(addr, "root").await;
    let (status, answer) = users_call(
        addr,
        &root,
        reqwest::Method::DELETE,
        "/api/v1/users/ada",
        None,
    )
    .await;
    assert_eq!(status, 204, "{answer}");
    assert!(
        auth.overlay_grants_of("bob", "team", "bobs.md")
            .await
            .unwrap()
            .iter()
            .all(|g| g.grantee.as_deref() != Some("ada")),
        "what ada held went"
    );
    assert_eq!(
        f.engine.account_drafts("ada").await.unwrap(),
        vec![("team".to_string(), 2)],
        "her drafts stay, and nobody asked to end them"
    );

    // Refused, and no account stands.
    let new = serde_json::json!({ "name": "ada", "password": "pw1234567890", "role": "editor" });
    let (status, answer) = users_call(
        addr,
        &root,
        reqwest::Method::POST,
        "/api/v1/users",
        Some(new.clone()),
    )
    .await;
    assert_eq!(status, 409, "{answer}");
    let detail = answer["detail"].as_str().unwrap();
    assert!(detail.contains("2 in team"), "{detail}");
    assert!(detail.contains("users discard-drafts ada"), "{detail}");
    assert!(auth.user("ada").await.unwrap().is_none());
    assert_eq!(f.engine.account_drafts("ada").await.unwrap().len(), 1);

    // Another name is made as before.
    let other = serde_json::json!({ "name": "cleo", "password": "pw1234567890", "role": "editor" });
    let (status, answer) = users_call(
        addr,
        &root,
        reqwest::Method::POST,
        "/api/v1/users",
        Some(other),
    )
    .await;
    assert_eq!(status, 201, "{answer}");

    // The way out is an admin's, and not for a name with an account.
    let bob = sign_in(addr, "bob").await;
    let (status, _) = users_call(
        addr,
        &bob,
        reqwest::Method::DELETE,
        "/api/v1/users/ada/drafts",
        None,
    )
    .await;
    assert_eq!(status, 403);
    let (status, answer) = users_call(
        addr,
        &root,
        reqwest::Method::DELETE,
        "/api/v1/users/bob/drafts",
        None,
    )
    .await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(f.engine.account_drafts("bob").await.unwrap().len(), 1);

    let (status, report) = users_call(
        addr,
        &root,
        reqwest::Method::DELETE,
        "/api/v1/users/ada/drafts",
        None,
    )
    .await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["domains"][0]["discarded"], 2, "{report}");
    assert!(f.engine.account_drafts("ada").await.unwrap().is_empty());
    assert!(
        auth.overlay_grants_of("ada", "team", "plan.md")
            .await
            .unwrap()
            .iter()
            .all(|g| g.revoked_at.is_some()),
        "the links she gave ended with her drafts"
    );
    assert!(
        overlay_journal::journal_entries(&f.state, "team")
            .entries
            .iter()
            .all(|entry| entry.actor != "ada"),
        "an index wipe does not bring them back"
    );

    // Now the name is free.
    let (status, answer) = users_call(
        addr,
        &root,
        reqwest::Method::POST,
        "/api/v1/users",
        Some(new),
    )
    .await;
    assert_eq!(status, 201, "{answer}");
}

async fn new_account(
    addr: std::net::SocketAddr,
    admin: &(String, String),
    name: &str,
) -> (u16, serde_json::Value) {
    let (status, answer) = users_call(
        addr,
        admin,
        reqwest::Method::POST,
        "/api/v1/users",
        Some(serde_json::json!({ "name": name, "password": "pw1234567890", "role": "editor" })),
    )
    .await;
    (status, answer)
}

async fn remove_account(addr: std::net::SocketAddr, admin: &(String, String), name: &str) {
    let (status, answer) = users_call(
        addr,
        admin,
        reqwest::Method::DELETE,
        &format!("/api/v1/users/{name}"),
        None,
    )
    .await;
    assert_eq!(status, 204, "{answer}");
}

/// A text kept from a review draft goes to the draft's owner only, matched by
/// name, so it counts as a draft: a new account is refused, the sentence shows
/// no word of it, and only an admin's discard ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kept_text_of_a_removed_account_never_reaches_a_new_one() {
    let (f, addr, auth) = served_review_instance().await;
    for (who, role) in [("root", Role::Admin), ("ada", Role::Editor)] {
        auth.add_user(who, who, None, role, "pw1234567890")
            .await
            .unwrap();
    }
    let kept_root = f.state.join("kept");
    crystalline_core::kept::write(
        &kept_root,
        "team",
        Some("ada"),
        crystalline_core::kept::KeptKind::Engram,
        "plan.md",
        crystalline_core::time::now(),
        "OLD ADA PRIVATE TEXT",
    )
    .unwrap();
    // A comment she sent, which her reading right alone reaches.
    let comment = crystalline_core::kept::write(
        &kept_root,
        "team",
        None,
        crystalline_core::kept::KeptKind::Comment,
        "page.md",
        crystalline_core::time::now(),
        "OLD ADA COMMENT",
    )
    .unwrap();
    crystalline_core::kept::record_sender(
        &comment,
        &crystalline_core::kept::Sender {
            account: "ada".to_string(),
            name: "Ada".to_string(),
        },
    )
    .unwrap();

    let root = sign_in(addr, "root").await;
    remove_account(addr, &root, "ada").await;
    assert_eq!(
        f.engine.account_drafts("ada").await.unwrap(),
        vec![("team".to_string(), 2)]
    );

    // A new account is refused, and the sentence shows no word of the text.
    let (status, answer) = new_account(addr, &root, "ada").await;
    if status == 201 {
        // What the review ran: the new account reads the old person's words.
        let ada = sign_in(addr, "ada").await;
        let (_, kept) = users_call(
            addr,
            &ada,
            reqwest::Method::GET,
            "/api/v1/domains/team/kept",
            None,
        )
        .await;
        let draft = kept["kept"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|k| k["draft"] == true);
        let id = draft.map_or("", |k| k["id"].as_str().unwrap_or_default());
        let (_, read) = users_call(
            addr,
            &ada,
            reqwest::Method::GET,
            &format!("/api/v1/domains/team/kept/{id}"),
            None,
        )
        .await;
        panic!("the new account was made and reads: {read}");
    }
    assert_eq!(status, 409, "{answer}");
    assert!(!answer.to_string().contains("PRIVATE"), "{answer}");

    // The way out ends them.
    let (status, report) = users_call(
        addr,
        &root,
        reqwest::Method::DELETE,
        "/api/v1/users/ada/drafts",
        None,
    )
    .await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["domains"][0]["discarded"], 2, "{report}");
    assert!(
        crystalline_core::kept::held_by(&kept_root, "ada")
            .unwrap()
            .is_empty()
    );

    let (status, answer) = new_account(addr, &root, "ada").await;
    assert_eq!(status, 201, "{answer}");
    let ada = sign_in(addr, "ada").await;
    let (status, kept) = users_call(
        addr,
        &ada,
        reqwest::Method::GET,
        "/api/v1/domains/team/kept",
        None,
    )
    .await;
    assert_eq!(status, 200, "{kept}");
    assert!(!kept.to_string().contains("plan.md"), "{kept}");
}

/// The machine owner never has a row in `users`, so a check that only asks about
/// accounts lets it through. Its drafts are live work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_machine_owners_drafts_are_not_a_removed_accounts() {
    let (f, addr, auth) = served_review_instance().await;
    auth.add_user("root", "root", None, Role::Admin, "pw1234567890")
        .await
        .unwrap();
    f.draft("team", "owner", "plan.md", ALICE_DRAFT).await;
    let root = sign_in(addr, "root").await;
    for name in ["owner", "OWNER"] {
        let (status, answer) = users_call(
            addr,
            &root,
            reqwest::Method::DELETE,
            &format!("/api/v1/users/{name}/drafts"),
            None,
        )
        .await;
        assert_eq!(status, 409, "{answer}");
    }
    // The engine itself refuses, so the control socket gets the same answer.
    let refused = f.engine.discard_account_drafts("owner", "owner").await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(
        f.engine.account_drafts("owner").await.unwrap(),
        vec![("team".to_string(), 1)]
    );
}

/// The engine's own check refuses a live account for every caller, whichever
/// route brought it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_refuses_to_discard_a_live_accounts_drafts() {
    let (f, _addr, auth) = served_review_instance().await;
    auth.add_user("ada", "ada", None, Role::Editor, "pw1234567890")
        .await
        .unwrap();
    f.draft("team", "ada", "plan.md", ALICE_DRAFT).await;
    let refused = f.engine.discard_account_drafts("ada", "owner").await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(f.engine.account_drafts("ada").await.unwrap().len(), 1);
}

/// One unreadable folder used to refuse every new name on the instance. A folder
/// only somebody else's drafts live in now refuses only that somebody. A folder
/// every name's drafts live under still refuses, and the admin reads which domain
/// and where to look.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_folder_refuses_only_the_names_it_can_hold() {
    use std::os::unix::fs::PermissionsExt as _;
    let (f, addr, auth) = served_review_instance().await;
    auth.add_user("root", "root", None, Role::Admin, "pw1234567890")
        .await
        .unwrap();
    f.file("team", "bob", "assets/deck.png", DECK_PNG).await;
    let root = sign_in(addr, "root").await;
    let domain_folder = f.state.join("overlays/team");
    let bobs = domain_folder.join("bob");
    let set = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };

    set(&bobs, 0o000);
    let (cleo, cleo_answer) = new_account(addr, &root, "cleo").await;
    let (bob, bob_answer) = new_account(addr, &root, "bob").await;
    set(&bobs, 0o755);
    assert_eq!(cleo, 201, "{cleo_answer}");
    assert_eq!(bob, 500, "{bob_answer}");

    set(&domain_folder, 0o000);
    let (dana, dana_answer) = new_account(addr, &root, "dana").await;
    set(&domain_folder, 0o755);
    assert_eq!(dana, 500, "{dana_answer}");
    let detail = dana_answer["detail"].as_str().unwrap();
    assert!(detail.contains("'team'"), "{detail}");
    assert!(detail.contains("log"), "{detail}");
    assert!(!detail.contains("try again"), "{detail}");
}

/// Every place a draft can live counts: what only the journal holds so far, which
/// a sync brings back, and what a domain that stopped reviewing still holds, which
/// comes back if it reviews again. The discard ends both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_count_sees_the_journal_and_a_domain_that_stopped_reviewing() {
    let (f, addr, auth) = served_review_instance().await;
    auth.add_user("root", "root", None, Role::Admin, "pw1234567890")
        .await
        .unwrap();
    let root = sign_in(addr, "root").await;

    // A draft only in the journal: no row, and a sync would make one.
    overlay_journal::journal_write(&f.state, "team", "ada", "only-here.md", ALICE_DRAFT).unwrap();
    assert_eq!(
        f.engine.account_drafts("ada").await.unwrap(),
        vec![("team".to_string(), 1)]
    );
    let (status, answer) = new_account(addr, &root, "ada").await;
    assert_eq!(status, 409, "{answer}");

    // A file left while the domain no longer reviews.
    f.file("team", "ada", "assets/deck.png", DECK_PNG).await;
    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("ada", FoldChoice::Discard)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let leftover = f.state.join("overlays/team/ada/files/assets");
    std::fs::create_dir_all(&leftover).unwrap();
    std::fs::write(leftover.join("deck.png"), DECK_PNG).unwrap();
    assert!(
        !f.engine.account_drafts("ada").await.unwrap().is_empty(),
        "the leftover counts"
    );

    let (status, report) = users_call(
        addr,
        &root,
        reqwest::Method::DELETE,
        "/api/v1/users/ada/drafts",
        None,
    )
    .await;
    assert_eq!(status, 200, "{report}");
    assert!(f.engine.account_drafts("ada").await.unwrap().is_empty());
    assert!(!f.state.join("overlays/team/ada").exists());
    let (status, answer) = new_account(addr, &root, "ada").await;
    assert_eq!(status, 201, "{answer}");
}

/// A discard that fails half way says what went, and a domain with a failure does
/// not stop the next. The drafts stay counted, so the name stays refused.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_discard_that_fails_half_way_says_what_went() {
    use std::os::unix::fs::PermissionsExt as _;
    let (f, addr, auth) = served_review_instance().await;
    auth.add_user("root", "root", None, Role::Admin, "pw1234567890")
        .await
        .unwrap();
    f.draft("team", "ada", "plan.md", ALICE_DRAFT).await;
    f.file("team", "ada", "assets/deck.png", DECK_PNG).await;
    let root = sign_in(addr, "root").await;
    let files = f.state.join("overlays/team/ada/files/assets");
    assert!(files.is_dir(), "the fixture's layout");
    std::fs::set_permissions(&files, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (status, report) = users_call(
        addr,
        &root,
        reqwest::Method::DELETE,
        "/api/v1/users/ada/drafts",
        None,
    )
    .await;
    std::fs::set_permissions(&files, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(status, 200, "{report}");
    let row = &report["domains"][0];
    assert_eq!(
        row["discarded"], 1,
        "the draft went before the failure: {report}"
    );
    assert!(row["error"].is_string(), "{report}");
    assert!(!f.engine.account_drafts("ada").await.unwrap().is_empty());
}

/// A socket can outlive its session. A room over a removed account's draft saves
/// and closes at the removal, and one still open counts, so what is typed there
/// never lands on a new account.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_room_over_a_removed_accounts_draft_keeps_the_name_refused() {
    let f = review_fixture().await;
    let sessions = crystalline_service::collab::session::CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    let _joined = sessions.join("team", "plan", Some("ada")).await.unwrap();
    assert_eq!(
        f.engine.account_drafts("ada").await.unwrap(),
        vec![("team".to_string(), 1)],
        "the open room counts"
    );
    assert!(f.engine.clear_name_for_new_account("ada").await.is_err());
    f.engine.forget_removed_account("ada").await;
    assert_eq!(sessions.session_count().await, 0, "the removal closed it");
}

/// A draft left because it is open keeps the files beside it: the live editor
/// still needs them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_left_open_keeps_its_files() {
    let f = review_fixture().await;
    let sessions = crystalline_service::collab::session::CollabSessions::new(f.engine.clone());
    f.engine.set_collab_sessions(&sessions);
    f.draft("team", "ada", "plan.md", ALICE_DRAFT).await;
    f.file("team", "ada", "assets/deck.png", DECK_PNG).await;
    let _joined = sessions.join("team", "plan", Some("ada")).await.unwrap();

    let report = f
        .engine
        .discard_account_drafts("ada", "root")
        .await
        .unwrap();
    assert_eq!(report["domains"][0]["left"][0], "plan.md", "{report}");
    assert!(
        f.state
            .join("overlays/team/ada/files/assets/deck.png")
            .exists(),
        "{report}"
    );
    assert!(!f.engine.account_drafts("ada").await.unwrap().is_empty());
}

/// A skill engram `name`, as the file for `agent-skills/<name>.md`.
fn skill_text(name: &str) -> String {
    format!(
        "---\ntype: skill\ntitle: Skill {name}\npermalink: agent-skills/{name}\nname: {name}\ndescription: Does the {name} job.\nversion: 1.0.0\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-01-03\n---\n\n# Skill {name}\n\nRun it.\n"
    )
}

/// The attachment paths `V108` names for one actor of `team`, sorted. An
/// attachment finding carries its path as the title.
async fn v108_for(f: &Fixture, scope: &Scope) -> Vec<String> {
    let v = f
        .engine
        .evolve_detect(
            &crystalline_service::params::EvolveParams {
                domains: vec!["team".to_string()],
                rules: vec!["V108".to_string()],
                limit: Some(50),
                today: Some("2027-01-01".to_string()),
                ..Default::default()
            },
            scope,
        )
        .await
        .unwrap();
    let mut out: Vec<String> = v["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["title"].as_str().unwrap().to_string())
        .collect();
    out.sort();
    out
}

/// A skill engram only the author drafted owns its folder for that author,
/// so her uploaded files are not orphans in her own sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_skill_owns_its_folder_in_the_authors_sweep() {
    let f = review_fixture().await;
    f.draft("team", "alice", "agent-skills/n.md", &skill_text("n"))
        .await;
    f.file("team", "alice", "assets/skills/n/run.sh", b"echo hi")
        .await;
    f.file("team", "alice", "assets/skills/ghost/a.sh", b"echo")
        .await;
    assert_eq!(
        v108_for(&f, &scope_of("alice")).await,
        vec!["assets/skills/ghost/a.sh".to_string()],
        "n is owned by her draft, ghost has no owner"
    );
}

/// An author whose draft renames a base skill must not be told to delete the
/// files the team's skill still owns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_that_renames_a_base_skill_keeps_the_base_folder_owned() {
    let f = review_fixture().await;
    let dir = f.domain_root("team");
    std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
    std::fs::create_dir_all(dir.join("assets/skills/n")).unwrap();
    std::fs::write(dir.join("agent-skills/n.md"), skill_text("n")).unwrap();
    std::fs::write(dir.join("assets/skills/n/helper.sh"), b"echo").unwrap();
    f.engine.sync(None).await.unwrap();
    assert!(v108_for(&f, &scope_of("alice")).await.is_empty());

    // What a room save leaves: the draft names another skill, no file moves.
    f.draft(
        "team",
        "alice",
        "agent-skills/n.md",
        &skill_text("n").replace("name: n\n", "name: m\n"),
    )
    .await;
    assert!(
        v108_for(&f, &scope_of("alice")).await.is_empty(),
        "the base skill n still owns its folder"
    );
}

/// A base skill `n` on disk with two files, synced.
async fn base_skill_with_files(f: &Fixture) -> PathBuf {
    let dir = f.domain_root("team");
    std::fs::create_dir_all(dir.join("agent-skills")).unwrap();
    std::fs::create_dir_all(dir.join("assets/skills/n")).unwrap();
    std::fs::write(dir.join("agent-skills/n.md"), skill_text("n")).unwrap();
    std::fs::write(dir.join("assets/skills/n/run.sh"), b"echo run").unwrap();
    std::fs::write(dir.join("assets/skills/n/notes.txt"), b"notes").unwrap();
    f.engine.sync(None).await.unwrap();
    dir
}

/// The attachment paths `scope` sees in `team`, sorted.
async fn attachments_seen(f: &Fixture, scope: &Scope) -> Vec<String> {
    let mut paths: Vec<String> = f
        .engine
        .attachment_list_as("team", scope)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.path)
        .collect();
    paths.sort();
    paths
}

const BASE_SKILL_FILES: [&str; 2] = ["assets/skills/n/notes.txt", "assets/skills/n/run.sh"];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_rename_moves_the_folder_for_the_author_only() {
    let f = review_fixture().await;
    let dir = base_skill_with_files(&f).await;
    let receipt = f
        .engine
        .edit_engram_as(
            &EditParams {
                identifier: "agent-skills/n".to_string(),
                domain: "team".to_string(),
                operation: "set_frontmatter".to_string(),
                key: Some("name".to_string()),
                value: Some("m".to_string()),
                ..EditParams::default()
            },
            None,
            &alice(),
        )
        .await
        .unwrap();
    assert_eq!(receipt["draft"], true, "{receipt}");
    assert_eq!(
        receipt["skill_files_moved"].as_array().unwrap().len(),
        2,
        "{receipt}"
    );
    assert_eq!(
        attachments_seen(&f, &alice()).await,
        ["assets/skills/m/notes.txt", "assets/skills/m/run.sh"]
    );
    assert_eq!(
        attachments_seen(&f, &scope_of("bob")).await,
        BASE_SKILL_FILES
    );
    assert!(dir.join("assets/skills/n/run.sh").exists());
    assert!(!dir.join("assets/skills/m").exists());
    assert!(
        std::fs::read_to_string(dir.join("agent-skills/n.md"))
            .unwrap()
            .contains("\nname: n\n")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_move_within_the_domain_leaves_the_folder() {
    let f = review_fixture().await;
    let dir = base_skill_with_files(&f).await;
    let receipt = f
        .engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: "agent-skills/n".to_string(),
                domain: "team".to_string(),
                destination: "ops/n.md".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &alice(),
        )
        .await
        .unwrap();
    assert_eq!(receipt["draft"], true, "{receipt}");
    assert_eq!(attachments_seen(&f, &alice()).await, BASE_SKILL_FILES);
    assert!(dir.join("agent-skills/n.md").exists());
    assert!(dir.join("assets/skills/n/run.sh").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_delete_of_a_skill_tombstones_its_files_for_the_author_only() {
    let f = review_fixture().await;
    let dir = base_skill_with_files(&f).await;
    let receipt = f
        .engine
        .delete_engram_as(
            &DeleteParams {
                identifier: "agent-skills/n".to_string(),
                domain: "team".to_string(),
                expected_checksum: None,
            },
            None,
            &alice(),
        )
        .await
        .unwrap();
    assert_eq!(receipt["draft"], true, "{receipt}");
    assert_eq!(
        receipt["skill_files_deleted"].as_array().unwrap().len(),
        2,
        "{receipt}"
    );
    assert!(attachments_seen(&f, &alice()).await.is_empty());
    assert_eq!(
        attachments_seen(&f, &scope_of("bob")).await,
        BASE_SKILL_FILES
    );
    assert!(dir.join("assets/skills/n/run.sh").exists());
    assert!(dir.join("assets/skills/n/notes.txt").exists());
}

// --- skill engrams in review mode -------------------------------------------

/// A finished skill engram named `name` whose body says `body`.
fn team_skill(name: &str, body: &str) -> String {
    format!(
        "---\ntype: skill\ntitle: {name}\npermalink: agent-skills/{name}\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-12-01\nname: {name}\ndescription: The {name} skill.\nversion: 1.0.0\n---\n\n# {name}\n\n{body}\n"
    )
}

/// A `write_engram` of the skill engram `name` into `agent-skills/`.
fn team_skill_write(name: &str, body: &str) -> WriteParams {
    WriteParams {
        path: None,
        base64: None,
        domain: "team".to_string(),
        title: name.to_string(),
        content: Some(body.to_string()),
        folder: Some("agent-skills".to_string()),
        engram_type: Some("skill".to_string()),
        tags: vec!["team".to_string()],
        status: Some("stable".to_string()),
        metadata: Some(serde_json::json!({
            "name": name,
            "description": format!("The {name} skill."),
            "version": "1.0.0"
        })),
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

/// The served `SKILL.md` of the team skill `name` for `scope`, or `None`.
async fn served_skill_md(f: &Fixture, scope: &Scope, name: &str) -> Option<String> {
    let skill = f
        .engine
        .served_skill(scope, "domain/team", name)
        .await
        .unwrap()?;
    Some(String::from_utf8(skill.files[0].bytes.clone()).unwrap())
}

/// Folding a draft skill engram off review mode moves the skill list of a
/// subscriber who could not see the draft, and the fold tells it.
#[tokio::test]
async fn a_review_fold_of_a_skill_engram_is_announced() {
    let f = build_fixture_deciding(MANIFEST, true, true, None, false, false, true).await;
    let sink = Arc::new(crate::support::Recording::default());
    let _g = f
        .engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    f.engine
        .write_engram_as(
            &team_skill_write("fold-checks", "Check it."),
            None,
            &account("alice"),
        )
        .await
        .unwrap();
    assert_eq!(sink.resources(), 0, "her draft is not in the owner's list");

    f.engine
        .set_review_mode(
            "team",
            None,
            folds(&[("alice", FoldChoice::Fold)]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(sink.resources(), 1, "the fold put it in the owner's list");
    assert!(
        served_skill_md(&f, &Scope::Unrestricted, "fold-checks")
            .await
            .is_some()
    );
}

/// A draft skill engram, with a draft file, is served to its author and to
/// nobody else; a draft edit of a skill the team holds is served to its
/// author, while every other reader keeps the team's text.
#[tokio::test]
async fn a_draft_skill_is_served_to_its_author_only() {
    let f = build_fixture_deciding(MANIFEST, true, true, None, false, false, true).await;
    // The author is an admin, who keeps the config.yaml decision; the other
    // reader is a plain account, who goes by his own decision and holds the
    // machine's, so what he is not served is the draft.
    let author = Scope::User {
        account: "alice".to_string(),
        admin: true,
    };
    let other = account("bob");
    crate::support::accounts_deciding(
        &f.engine,
        &f.root.join("web-auth.db"),
        &["bob"],
        &[("team", crystalline_core::config::Provision::all())],
    )
    .await;
    assert!(
        f.engine.hidden_for(&other).await.unwrap().is_empty(),
        "bob reads the team domain, so what he is not served is the draft"
    );

    f.engine
        .write_engram_as(
            &team_skill_write("draft-checks", "Check the draft."),
            None,
            &author,
        )
        .await
        .unwrap();
    f.engine
        .attachment_write_as(
            "team",
            "assets/skills/draft-checks/run.sh",
            b"echo draft\n".to_vec(),
            &author,
        )
        .await
        .unwrap();
    let theirs = f
        .engine
        .served_skill(&author, "domain/team", "draft-checks")
        .await
        .unwrap()
        .expect("the author is served her draft skill");
    assert_eq!(
        theirs
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md", "run.sh"]
    );
    assert!(
        String::from_utf8_lossy(&theirs.files[0].bytes).contains("Check the draft."),
        "with her draft text"
    );
    assert!(
        f.engine
            .served_skills(&author)
            .await
            .unwrap()
            .iter()
            .any(|skill| skill.name == "draft-checks")
    );
    assert!(served_skill_md(&f, &other, "draft-checks").await.is_none());
    assert!(
        !f.engine
            .served_skills(&other)
            .await
            .unwrap()
            .iter()
            .any(|skill| skill.name == "draft-checks"),
        "nor listed for anybody else"
    );

    let dir = f.domain_root("team").join("agent-skills");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("merged-checks.md"),
        team_skill("merged-checks", "The team's text."),
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    f.engine
        .edit_engram_as(
            &EditParams {
                identifier: "agent-skills/merged-checks".to_string(),
                domain: "team".to_string(),
                operation: "find_replace".to_string(),
                find_text: Some("The team's text.".to_string()),
                content: Some("Her draft text.".to_string()),
                ..EditParams::default()
            },
            None,
            &author,
        )
        .await
        .unwrap();
    let hers = served_skill_md(&f, &author, "merged-checks").await.unwrap();
    assert!(hers.contains("Her draft text."), "{hers}");
    let his = served_skill_md(&f, &other, "merged-checks").await.unwrap();
    assert!(his.contains("The team's text."), "{his}");
}

/// A status must leave the daemon able to answer others, so none of the walks
/// behind it may run on the thread that serves requests. A reviewing domain
/// asked for detail is the status with the most of them, and the probe-free
/// retry is the other path to them. `tokio::test` runs on the current thread,
/// which stands for the serving one here.
#[tokio::test]
async fn a_status_walks_the_working_tree_only_off_the_serving_thread() {
    use crystalline_remote::changes::walk_log;

    let f = reviewed_origin_fixture().await;
    let root = f.domain_root("team");
    std::fs::write(
        root.join("smuggled.md"),
        PLAN.replace("permalink: plan", "permalink: smuggled"),
    )
    .unwrap();
    let serving = std::thread::current().id();

    for offline in [false, true] {
        if offline {
            f.mock().fail_branch_head_offline("main");
        }
        walk_log::take(&root);
        let status = f
            .engine
            .origin_status(Some("team"), true, false, &Scope::Unrestricted)
            .await
            .unwrap();
        assert_eq!(status["domains"][0]["probe_error"].is_string(), offline);
        let walks = walk_log::take(&root);
        assert!(!walks.is_empty(), "the status did read the tree");
        assert!(
            walks.iter().all(|walk| walk.thread != serving),
            "a walk ran on the serving thread: {walks:?}"
        );
    }
}

/// One HTTP exchange over a blocking socket, so the client needs nothing from
/// the runtime the server is on. `None` when no answer came in time.
fn blocking_get(addr: std::net::SocketAddr, path: &str, cookie: &str) -> Option<String> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(addr).ok()?;
    // Longer than a held walk waits, so a slow machine fails no request.
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .ok()?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).ok()?;
    Some(answer)
}

/// The reviewed team domain behind the production HTTP router, and the cookie
/// of an admin signed in there.
async fn served_team() -> (Fixture, std::net::SocketAddr, String) {
    let f = build_fixture(MANIFEST, true, true, None, true, true).await;
    let auth = Arc::new(AuthStore::open(&f.root.join("web-auth.db")).await.unwrap());
    auth.add_user("alice", "alice", None, Role::Admin, "pw1234567890")
        .await
        .unwrap();
    let router = http_router(
        f.engine.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        &[],
        auth,
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let login = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&serde_json::json!({ "name": "alice", "password": "pw1234567890" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    (f, addr, cookie)
}

/// The two routes behind the share card and the domain picker.
const SYNC_ROUTES: [&str; 2] = ["/api/v1/domains/team/sync", "/api/v1/sync"];

/// The point of the whole change, end to end: while a sync page is still
/// reading a team domain's tree, the served instance goes on answering
/// everyone else. One worker thread, so a walk on it would leave nobody to
/// answer. The walk held here is the only one of the request, so there is no
/// later one that could stop the instance after all.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn the_instance_answers_while_a_status_is_still_reading_the_tree() {
    use crystalline_remote::changes::walk_log;

    let (f, addr, cookie) = served_team().await;
    let root = f.domain_root("team");
    for route in SYNC_ROUTES {
        walk_log::take(&root);
        let hold = walk_log::hold(&root);
        let status = {
            let cookie = cookie.clone();
            std::thread::spawn(move || blocking_get(addr, route, &cookie))
        };
        let waiting = std::time::Instant::now();
        while walk_log::peek(&root) == 0 {
            assert!(
                waiting.elapsed() < std::time::Duration::from_secs(10),
                "{route} never reached the tree"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let health = blocking_get(addr, "/health", "");
        let finished_early = status.is_finished();
        drop(hold);

        let health = health.expect("/health went unanswered while a status read the tree");
        assert!(health.starts_with("HTTP/1.1 200"), "{health}");
        assert!(!finished_early, "{route} answered before its walk was done");
        let status = status
            .join()
            .unwrap()
            .expect("the status answers once read");
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        assert_eq!(walk_log::take(&root).len(), 1, "{route} walks once");
    }
}

/// Both sync routes answer whose work is waiting from the walk their status
/// made: one walk per domain, and not on the thread that serves requests,
/// which on this runtime is the test's own.
#[tokio::test]
async fn a_sync_page_walks_the_tree_once_and_off_the_serving_thread() {
    use crystalline_remote::changes::walk_log;

    let (f, addr, cookie) = served_team().await;
    let root = f.domain_root("team");
    let generated = "generated: { by: human:alice, at: 2026-08-29T09:00:00+00:00 }\n---\n";
    std::fs::write(
        root.join("hers.md"),
        PLAN.replace("permalink: plan", "permalink: hers").replacen(
            "\n---\n",
            &format!("\n{generated}"),
            1,
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("other.md"),
        PLAN.replace("permalink: plan", "permalink: other"),
    )
    .unwrap();
    let serving = std::thread::current().id();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    for route in SYNC_ROUTES {
        walk_log::take(&root);
        let answer: serde_json::Value = client
            .get(format!("http://{addr}{route}"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let walks = walk_log::take(&root);
        assert_eq!(walks.len(), 1, "{route}: {walks:?}");
        assert_ne!(walks[0].thread, serving, "{route} walks where it serves");
        let entry = answer.get("domains").map_or(&answer, |rows| &rows[0]);
        assert_eq!(entry["local_changes"], 2, "{answer}");
        assert_eq!(entry["owned_changes"], 1, "{answer}");
    }
}

/// One status, one reading of the tree. A reviewing domain asked for detail
/// needs the count, the change list and the out-of-band list; all three come
/// from that one reading, online and offline, and agree.
#[tokio::test]
async fn a_status_reads_the_tree_once_for_everything_it_reports() {
    use crystalline_remote::changes::walk_log;

    let f = reviewed_origin_fixture().await;
    let root = f.domain_root("team");
    std::fs::write(
        root.join("smuggled.md"),
        PLAN.replace("permalink: plan", "permalink: smuggled"),
    )
    .unwrap();
    std::fs::remove_file(root.join("plan.md")).unwrap();

    for offline in [false, true] {
        if offline {
            f.mock().fail_branch_head_offline("main");
        }
        walk_log::take(&root);
        let status = f
            .engine
            .origin_status(Some("team"), true, false, &Scope::Unrestricted)
            .await
            .unwrap();
        let entry = &status["domains"][0];
        assert_eq!(walk_log::take(&root).len(), 1, "offline {offline}: {entry}");
        assert_eq!(entry["local_changes"], 2, "{entry}");
        assert_eq!(entry["detail"]["added"], serde_json::json!(["smuggled.md"]));
        assert_eq!(entry["detail"]["deleted"], serde_json::json!(["plan.md"]));
        assert_eq!(
            entry["out_of_band"],
            serde_json::json!(["plan.md", "smuggled.md"])
        );
    }
}

/// While a Reflection switch is pending the two lists read `reflections/`
/// differently: the count as ordinary files, the out-of-band list as the
/// declared Reflection. Sharing one reading must not blur that.
#[tokio::test]
async fn a_pending_reflection_switch_keeps_the_two_readings_apart() {
    let f = reviewed_origin_fixture().await;
    let root = f.domain_root("team");
    // Indexed as an ordinary engram first: that record is what holds the
    // switch pending once the MANIFEST turns it on.
    std::fs::create_dir_all(root.join("reflections")).unwrap();
    std::fs::write(
        root.join("reflections/note.md"),
        PLAN.replace("permalink: plan", "permalink: reflections/note"),
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    let manifest = std::fs::read_to_string(root.join("MANIFEST.md")).unwrap();
    std::fs::write(
        root.join("MANIFEST.md"),
        manifest.replacen("---\n", "---\nreflection: on\n", 1),
    )
    .unwrap();
    f.engine.sync(None).await.unwrap();
    assert!(
        !f.engine.reflection_effective("team").await.unwrap(),
        "the switch is pending"
    );

    let status = f
        .engine
        .origin_status(Some("team"), true, false, &Scope::Unrestricted)
        .await
        .unwrap();
    let entry = &status["domains"][0];
    assert_eq!(
        entry["detail"]["added"],
        serde_json::json!(["reflections/note.md"]),
        "{entry}"
    );
    assert_eq!(
        entry["out_of_band"],
        serde_json::json!(["MANIFEST.md"]),
        "{entry}"
    );
}

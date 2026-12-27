//! Where the evolve sweep's heavy work runs: on the blocking pool, one sweep
//! of the engine at a time, and never on a runtime worker.
//!
//! Every test reads what the engine's sweep watch saw: which piece started on
//! which thread, how many ran at once and how many sweeps waited. Nothing here
//! measures time; a timeout only ends a test that fails.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use crystalline_core::automation::Loop;
use crystalline_core::config::{DomainEntry, GlobalConfig, OriginConfig, ReviewMode};
use crystalline_index::{Store, StoreLock, TursoStore};
use crystalline_remote::state::OriginState;
use crystalline_service::engine::SweepPiece;
use crystalline_service::params::{DeleteParams, EditParams, EvolveParams, WriteParams};
use crystalline_service::{Engine, EngineError, Scope};
use serde_json::Value;
use tokio::sync::Notify;

const TODAY: &str = "2026-08-02";

/// Late enough that no attachment of a fixture is new to `V108`.
const MUCH_LATER: &str = "2099-01-01";

/// Only a failing test gets this far.
const TOO_LONG: Duration = Duration::from_secs(30);

fn engram(title: &str, permalink: &str, body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - team\nstatus: stable\nrecorded_at: 2026-07-25\n---\n\n{body}\n"
    )
}

/// `charter` holds a link nothing answers to (`V102`); `runbook` is whole.
const CHARTER: &str =
    "How the team works, and what [[Nobody Ever Wrote This Down]] would have said.";
const RUNBOOK: &str = "How the team restarts the importer.";
const DECK: &str = "The numbers of the quarter.\n\n![Deck](assets/deck.png)";

/// One engine over the file domains `one`, `two` and `three`, the file domain
/// `team` with an origin and unshared work, and the virtual domain `notes`,
/// each holding a charter and a runbook. `notes` also holds a deck that shows
/// `assets/deck.png`, beside `assets/stray.png`, which nothing shows. With
/// `review` every domain is in review mode.
async fn fixture(review: bool) -> (tempfile::TempDir, Arc<Engine>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut cfg = GlobalConfig::default();
    for name in ["one", "two", "three", "team"] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (title, permalink, body) in [
            ("Charter", "charter", CHARTER),
            ("Runbook", "runbook", RUNBOOK),
        ] {
            std::fs::write(
                dir.join(format!("{permalink}.md")),
                engram(title, permalink, body),
            )
            .unwrap();
        }
        cfg.domains.insert(name.to_string(), DomainEntry::file(dir));
    }
    cfg.domains.get_mut("team").unwrap().origin = Some(OriginConfig {
        repo: "acme/team".to_string(),
        path: None,
        branch: None,
        poll_secs: None,
    });
    OriginState::new("acme/team", "main")
        .save(&root.join("origins").join("team"))
        .unwrap();
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());

    let store: Arc<StoreLock<dyn Store>> =
        Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
    let config_path = root.join("config.yaml");
    let build = |cfg: GlobalConfig| {
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        Arc::new(
            Engine::new(store.clone(), cfg, None, Some(config_path.clone()))
                .with_origins_dir(root.join("origins"))
                .with_state_dir(root.join("state")),
        )
    };
    // The shared rows go in before review mode is on, where a write would be
    // the writer's own draft.
    let mut engine = build(cfg.clone());
    engine.sync(None).await.unwrap();
    for (title, body) in [("Charter", CHARTER), ("Runbook", RUNBOOK)] {
        write(&engine, "notes", title, body, &Scope::Unrestricted).await;
    }
    for name in ["deck.png", "stray.png"] {
        engine
            .attachment_write(
                "notes",
                &format!("assets/{name}"),
                format!("PNG bytes of {name}").into_bytes(),
            )
            .await
            .unwrap();
    }
    write(&engine, "notes", "Deck", DECK, &Scope::Unrestricted).await;
    if review {
        for entry in cfg.domains.values_mut() {
            entry.review = Some(ReviewMode::Overlay);
        }
        engine = build(cfg);
    }
    (tmp, engine)
}

fn account(name: &str) -> Scope {
    Scope::User {
        account: name.to_string(),
        admin: false,
    }
}

async fn write(engine: &Engine, domain: &str, title: &str, body: &str, scope: &Scope) -> Value {
    engine
        .write_engram_as(
            &WriteParams {
                path: None,
                base64: None,
                domain: domain.to_string(),
                title: title.to_string(),
                content: Some(body.to_string()),
                folder: None,
                engram_type: None,
                tags: vec!["team".to_string()],
                status: None,
                metadata: None,
                overwrite: false,
                share_link: None,
                model: None,
                expected_checksum: None,
            },
            None,
            scope,
        )
        .await
        .unwrap()
}

async fn sweep(engine: &Engine, domain: &str, scope: &Scope) -> Result<Value, EngineError> {
    sweep_at(engine, domain, scope, TODAY).await
}

async fn sweep_at(
    engine: &Engine,
    domain: &str,
    scope: &Scope,
    today: &str,
) -> Result<Value, EngineError> {
    engine
        .evolve_detect(
            &EvolveParams {
                domains: vec![domain.to_string()],
                limit: Some(50),
                today: Some(today.to_string()),
                ..EvolveParams::default()
            },
            scope,
        )
        .await
}

fn spawn_sweep(engine: &Arc<Engine>, domain: &'static str) -> tokio::task::JoinHandle<Value> {
    let engine = Arc::clone(engine);
    tokio::spawn(async move { sweep(&engine, domain, &Scope::Unrestricted).await.unwrap() })
}

/// The engrams `V102` fires on, sorted.
fn dangling(value: &Value) -> Vec<&str> {
    column(value, "V102", "permalink")
}

/// The attachments `V108` calls unused, sorted. Its rows carry the path in
/// the title, since an attachment has no permalink.
fn unused(value: &Value) -> Vec<&str> {
    column(value, "V108", "title")
}

fn column<'v>(value: &'v Value, rule: &str, key: &str) -> Vec<&'v str> {
    let mut out: Vec<&str> = value["queue"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["rule"] == rule)
        .map(|row| row[key].as_str().unwrap())
        .collect();
    out.sort_unstable();
    out
}

/// Every started piece as `(piece, domain)`.
fn started(engine: &Engine) -> Vec<(&'static str, String)> {
    engine
        .sweep_watch()
        .started()
        .into_iter()
        .map(|p| (p.piece, p.domain))
        .collect()
}

fn named(pieces: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
    pieces.iter().map(|(p, d)| (*p, d.to_string())).collect()
}

/// A piece that stops at its start until [`Parked::release`]. Dropping it
/// releases too, so a test that fails does not leave the thread behind.
struct Parked {
    reached: Arc<Notify>,
    go: mpsc::Sender<()>,
}

impl Parked {
    async fn reached(&self) {
        soon(self.reached.notified()).await;
    }

    fn release(self) {
        let _ = self.go.send(());
    }
}

/// Park the next `piece` of a sweep of `domain`, once. Replaces the hook set
/// before; a piece already parked stays parked.
fn park(engine: &Engine, piece: &'static str, domain: &'static str) -> Parked {
    let reached = Arc::new(Notify::new());
    let (go, wait) = mpsc::channel();
    let wait = std::sync::Mutex::new(Some(wait));
    let said = Arc::clone(&reached);
    engine
        .sweep_watch()
        .set_hook(Arc::new(move |started: &SweepPiece| {
            if started.piece != piece || started.domain != domain {
                return;
            }
            let once = wait.lock().unwrap().take();
            if let Some(wait) = once {
                said.notify_one();
                let _ = wait.recv_timeout(TOO_LONG);
            }
        }));
    Parked { reached, go }
}

async fn soon<F: Future>(what: F) -> F::Output {
    tokio::time::timeout(TOO_LONG, what)
        .await
        .expect("this never came")
}

/// Wait until `done` holds.
async fn until(done: impl Fn() -> bool) {
    soon(async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
}

/// One runtime thread, the test's own. No piece may run there, for any kind of
/// domain and with the caller's drafts parsed or not.
#[tokio::test]
async fn the_sweeps_heavy_work_leaves_the_runtime_thread() {
    let (_tmp, engine) = fixture(true).await;
    let (alice, bob) = (account("alice"), account("bob"));
    for domain in ["one", "team", "notes"] {
        // One draft over a shared engram and one at a path of its own.
        let edited = engine
            .edit_engram_as(
                &EditParams {
                    identifier: "runbook".to_string(),
                    domain: domain.to_string(),
                    operation: "append".to_string(),
                    content: Some("See [[How Alice Would Restart It]].".to_string()),
                    ..EditParams::default()
                },
                None,
                &alice,
            )
            .await
            .unwrap();
        assert_eq!(edited["draft"], true, "{edited}");
        write(
            &engine,
            domain,
            "Sketch",
            "What [[Alice Has Not Written Yet]] will say.",
            &alice,
        )
        .await;
    }

    let me = std::thread::current().id();
    for domain in ["one", "team", "notes"] {
        for (who, scope, broken) in [
            ("no drafts", &bob, vec!["charter"]),
            ("two drafts", &alice, vec!["charter", "runbook", "sketch"]),
        ] {
            let before = engine.sweep_watch().started().len();
            let value = sweep(&engine, domain, scope).await.unwrap();
            assert_eq!(dangling(&value), broken, "{domain}, {who}: {value}");
            let pieces = engine.sweep_watch().started().split_off(before);
            let names: Vec<_> = pieces.iter().map(|p| p.piece).collect();
            // Only a domain with an origin has unshared work to walk. Each
            // caller here drafts, so their own files are looked through.
            let expected: &[&str] = match domain {
                "team" => &["walk", "files", "parse", "detect"],
                _ => &["files", "parse", "detect"],
            };
            assert_eq!(names, expected, "{domain}, {who}");
            for piece in &pieces {
                assert_ne!(
                    piece.thread, me,
                    "{domain}, {who}: {} ran on the runtime's thread",
                    piece.piece
                );
            }
        }
    }
}

/// The second sweep waits for the whole of the first, also between its pieces.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_sweeps_compute_one_after_the_other() {
    let (_tmp, engine) = fixture(false).await;
    let watch = engine.sweep_watch();

    let parsing = park(&engine, "parse", "one");
    let first = spawn_sweep(&engine, "one");
    parsing.reached().await;
    let second = spawn_sweep(&engine, "notes");
    until(|| watch.waiting() == 1 || watch.most_computing() > 1).await;
    assert_eq!(watch.most_computing(), 1, "{:?}", started(&engine));

    let detecting = park(&engine, "detect", "one");
    parsing.release();
    detecting.reached().await;
    assert_eq!(watch.waiting(), 1, "the permit stays between the pieces");
    detecting.release();
    soon(first).await.unwrap();
    soon(second).await.unwrap();

    assert_eq!(watch.most_computing(), 1);
    assert_eq!(
        started(&engine),
        named(&[
            ("parse", "one"),
            ("detect", "one"),
            ("parse", "notes"),
            ("detect", "notes"),
        ])
    );
}

/// A panic in any piece is the request's error, and the next sweep gets the
/// permit and the origin lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_in_a_sweep_fails_the_request_and_frees_the_permit() {
    let (_tmp, engine) = fixture(false).await;
    let watch = engine.sweep_watch();
    let healthy = sweep(&engine, "team", &Scope::Unrestricted).await.unwrap();

    for piece in ["walk", "parse", "detect"] {
        watch.set_hook(Arc::new(move |started: &SweepPiece| {
            assert_ne!(started.piece, piece, "a planted panic");
        }));
        let failed = soon(sweep(&engine, "team", &Scope::Unrestricted)).await;
        match failed {
            Err(EngineError::Internal(why)) => {
                assert!(why.contains(piece) && why.contains("team"), "{why}")
            }
            other => panic!("a panic in {piece} answered {other:?}"),
        }
        watch.clear_hook();
        let again = soon(sweep(&engine, "team", &Scope::Unrestricted))
            .await
            .unwrap();
        assert_eq!(again, healthy, "after a panic in {piece}");
    }
}

/// A client that leaves while its sweep computes frees nothing before the
/// work ended, and everything after it. One that leaves while its sweep waits
/// leaves the queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_sweep_gives_the_permit_back() {
    let (_tmp, engine) = fixture(false).await;
    let watch = engine.sweep_watch();

    // Dropped while it computes.
    let parsing = park(&engine, "parse", "one");
    let gone = spawn_sweep(&engine, "one");
    parsing.reached().await;
    gone.abort();
    assert!(soon(gone).await.unwrap_err().is_cancelled());
    let next = spawn_sweep(&engine, "two");
    until(|| watch.waiting() == 1 || watch.most_computing() > 1).await;
    assert_eq!(
        started(&engine),
        named(&[("parse", "one")]),
        "the parse nobody waits for still has the permit"
    );
    parsing.release();
    soon(next).await.unwrap();

    // Dropped while it waits.
    let parsing = park(&engine, "parse", "one");
    let first = spawn_sweep(&engine, "one");
    parsing.reached().await;
    let gone = spawn_sweep(&engine, "three");
    until(|| watch.waiting() == 1).await;
    gone.abort();
    assert!(soon(gone).await.unwrap_err().is_cancelled());
    assert_eq!(watch.waiting(), 0, "it left the queue");
    parsing.release();
    soon(first).await.unwrap();
    soon(spawn_sweep(&engine, "two")).await.unwrap();

    assert_eq!(watch.most_computing(), 1);
    assert_eq!(
        started(&engine),
        named(&[
            ("parse", "one"),
            ("parse", "two"),
            ("detect", "two"),
            ("parse", "one"),
            ("detect", "one"),
            ("parse", "two"),
            ("detect", "two"),
        ])
    );
}

/// An acknowledgment sweeps its domain too. Asked for while a status over
/// several domains runs, it is next after the domain in work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_acknowledgment_waits_for_one_domain_only() {
    let (_tmp, engine) = fixture(false).await;
    let watch = engine.sweep_watch();

    let parsing = park(&engine, "parse", "one");
    let status = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move {
            engine
                .automation_status(
                    Loop::Evolve,
                    &["one".to_string(), "two".to_string()],
                    &Scope::Unrestricted,
                )
                .await
                .unwrap()
        }
    });
    parsing.reached().await;
    let acknowledged = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move {
            engine
                .acknowledge_finding_as(
                    "three",
                    "charter",
                    "V102",
                    Some("left open on purpose"),
                    None,
                    None,
                    &Scope::Unrestricted,
                )
                .await
                .unwrap()
        }
    });
    until(|| watch.waiting() == 1 || watch.most_computing() > 1).await;
    parsing.release();
    let ack = soon(acknowledged).await.unwrap();
    assert_eq!(ack["rule"], "V102", "{ack}");
    soon(status).await.unwrap();

    assert_eq!(
        started(&engine),
        named(&[
            ("parse", "one"),
            ("detect", "one"),
            ("parse", "three"),
            ("detect", "three"),
            ("parse", "two"),
            ("detect", "two"),
        ])
    );
}

/// A share or a sync can change the domain while its sweep waits, for the
/// origin lock or for the permit. The sweep then reads the domain as it is
/// after the wait, never an old listing over new files.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sweep_reads_the_domain_as_it_is_after_the_wait() {
    let (tmp, engine) = fixture(false).await;
    let watch = engine.sweep_watch();

    // `one` holds the permit while `two` waits for it; `team` stands in its
    // own walk with the origin lock.
    for (parked_piece, parked_domain, domain) in [("parse", "one", "two"), ("walk", "team", "team")]
    {
        let parked = park(&engine, parked_piece, parked_domain);
        let other = (parked_domain != domain).then(|| spawn_sweep(&engine, parked_domain));
        if other.is_some() {
            parked.reached().await;
        }
        let waiting = spawn_sweep(&engine, domain);
        if other.is_some() {
            until(|| watch.waiting() == 1).await;
        } else {
            parked.reached().await;
        }

        let dir = tmp.path().join(domain);
        std::fs::rename(dir.join("runbook.md"), dir.join("handbook.md")).unwrap();
        std::fs::write(
            dir.join("late.md"),
            engram("Late", "late", "Came in while [[Somebody Else Swept]]."),
        )
        .unwrap();
        soon(engine.sync(None)).await.unwrap();
        parked.release();
        if let Some(other) = other {
            soon(other).await.unwrap();
        }

        let value = soon(waiting).await.unwrap();
        assert_eq!(value["unparsed"], 0, "{domain}: {value}");
        assert_eq!(dangling(&value), ["charter", "late"], "{domain}: {value}");
        let fresh = sweep(&engine, domain, &Scope::Unrestricted).await.unwrap();
        assert_eq!(value, fresh, "{domain}: nothing of the old listing is left");
    }
}

/// On a virtual domain too, a shared file stays in use as long as the shared
/// text shows it, whatever one account's draft says: `V108` reads the text
/// behind an edited and behind a deleted engram. A deleted engram itself is
/// gone for its author and for nobody else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drafts_on_a_virtual_domain_leave_the_shared_text_in_the_question() {
    let (_tmp, engine) = fixture(true).await;
    let (alice, bob, carol) = (account("alice"), account("bob"), account("carol"));

    let edited = engine
        .edit_engram_as(
            &EditParams {
                identifier: "deck".to_string(),
                domain: "notes".to_string(),
                operation: "find_replace".to_string(),
                find_text: Some("![Deck](assets/deck.png)".to_string()),
                content: Some("The deck is elsewhere now.".to_string()),
                ..EditParams::default()
            },
            None,
            &alice,
        )
        .await
        .unwrap();
    assert_eq!(edited["draft"], true, "{edited}");
    for gone in ["deck", "charter"] {
        engine
            .delete_engram_as(
                &DeleteParams {
                    identifier: gone.to_string(),
                    domain: "notes".to_string(),
                    expected_checksum: None,
                },
                None,
                &carol,
            )
            .await
            .unwrap();
    }

    for (who, scope, broken, engrams) in [
        ("dropped the reference", &alice, vec!["charter"], 3),
        ("no drafts", &bob, vec!["charter"], 3),
        ("deleted two", &carol, vec![], 1),
    ] {
        let value = sweep_at(&engine, "notes", scope, MUCH_LATER).await.unwrap();
        assert_eq!(unused(&value), ["assets/stray.png"], "{who}: {value}");
        assert_eq!(dangling(&value), broken, "{who}: {value}");
        assert_eq!(value["engrams_scanned"], engrams, "{who}: {value}");
        assert_eq!(value["unparsed"], 0, "{who}: {value}");
    }
}

/// An engram of a virtual domain that is deleted after the sweep listed it and
/// before it read the texts counts as unparsed, and the rest is swept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_gone_after_the_listing_counts_as_unparsed() {
    let (_tmp, engine) = fixture(true).await;
    // The caller's own files are looked through between the two.
    let parked = park(&engine, "files", "notes");
    let sweeping = spawn_sweep(&engine, "notes");
    parked.reached().await;
    {
        let store = engine.store();
        let store = store.lock().await;
        let id = store.domain_id("notes").await.unwrap().unwrap();
        store.delete_engram(id, "runbook.md").await.unwrap();
    }
    parked.release();
    let value = soon(sweeping).await.unwrap();
    assert_eq!(value["unparsed"], 1, "{value}");
    assert_eq!(value["engrams_scanned"], 2, "{value}");
    assert_eq!(dangling(&value), ["charter"], "{value}");
}

/// A sweep of a virtual domain sends the store as many content reads for fifty
/// engrams as for five, and one of them brings all the texts. Only the reads of
/// content are compared. The caller's drafts do not change that: their own text
/// wins, a draft at a path of its own is swept, and nobody else sees either.
async fn a_status_reads_a_virtual_domain_once_on(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.yaml");
    let mut cfg = GlobalConfig::default();
    let domains = [("small", 5), ("large", 50)];
    for (name, _) in domains {
        cfg.domains
            .insert(name.to_string(), DomainEntry::virtual_domain());
    }
    let build = |cfg: &GlobalConfig| {
        crystalline_core::config::save_yaml(&config_path, cfg).unwrap();
        Engine::new(store.clone(), cfg.clone(), None, Some(config_path.clone()))
            .with_state_dir(tmp.path().join("state"))
    };
    let engine = build(&cfg);
    for (name, engrams) in domains {
        for n in 1..=engrams {
            let body = if n == 1 { CHARTER } else { RUNBOOK };
            write(
                &engine,
                name,
                &format!("Page {n}"),
                body,
                &Scope::Unrestricted,
            )
            .await;
        }
    }
    for entry in cfg.domains.values_mut() {
        entry.review = Some(ReviewMode::Overlay);
    }
    let (engine, reads) = build(&cfg).with_counted_reads();
    let (alice, bob) = (account("alice"), account("bob"));
    for (name, _) in domains {
        let edited = engine
            .edit_engram_as(
                &EditParams {
                    identifier: "page-2".to_string(),
                    domain: name.to_string(),
                    operation: "append".to_string(),
                    content: Some("See [[How Alice Would Restart It]].".to_string()),
                    ..EditParams::default()
                },
                None,
                &alice,
            )
            .await
            .unwrap();
        assert_eq!(edited["draft"], true, "{edited}");
        write(
            &engine,
            name,
            "Sketch",
            "What [[Alice Has Not Written Yet]] will say.",
            &alice,
        )
        .await;
    }

    for (who, scope, own, broken) in [
        ("no drafts", &bob, 0, vec!["page-1"]),
        ("two drafts", &alice, 1, vec!["page-1", "page-2", "sketch"]),
    ] {
        let mut content_reads = Vec::new();
        for (name, engrams) in domains {
            reads.take();
            let status = engine
                .automation_status(Loop::Evolve, &[name.to_string()], scope)
                .await
                .unwrap();
            let seen = reads.take();
            let count = |method: &str| seen.get(method).copied().unwrap_or(0);
            assert_eq!(
                count("all_engram_contents"),
                1,
                "{name}, {who}: {seen:?}, {status}"
            );
            content_reads.push(count("all_engram_contents") + count("engram_content"));

            let value = sweep(&engine, name, scope).await.unwrap();
            assert_eq!(dangling(&value), broken, "{name}, {who}: {value}");
            assert_eq!(value["engrams_scanned"], engrams + own, "{name}, {who}");
            assert_eq!(value["unparsed"], 0, "{name}, {who}: {value}");
        }
        assert_eq!(content_reads[0], content_reads[1], "{who}: five and fifty");
    }
}

#[tokio::test]
async fn a_status_reads_a_virtual_domain_once() {
    let store = TursoStore::open_in_memory().await.unwrap();
    a_status_reads_a_virtual_domain_once_on(Arc::new(StoreLock::new(store))).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_status_reads_a_virtual_domain_once_on_postgres() {
    let Some(scratch) = crate::support::scratch_schema("cte") else {
        return;
    };
    let store = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .expect("open the postgres test schema");
    a_status_reads_a_virtual_domain_once_on(Arc::new(StoreLock::new(store))).await;
}

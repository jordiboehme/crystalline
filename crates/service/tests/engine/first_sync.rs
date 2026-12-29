//! The first sync of a daemon after a parser change: the walks come first,
//! the reparse of what an older parser derived goes on beside the rest of the
//! start, and an embed pass beside it loses no vector.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crystalline_core::PARSE_GENERATION;
use crystalline_core::config::{DomainEntry, GlobalConfig};
use crystalline_index::{
    DomainKind, EmbeddingProvider, EngramRecord, FileStamp, NewChunk, Store, StoreLock, TursoStore,
};
use crystalline_service::Engine;

/// Far past what a step needs, far short of forever.
const PATIENCE: Duration = Duration::from_secs(30);

fn text(title: &str, body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: {title}\npermalink: {title}\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {title}\n\n{body}\n"
    )
}

/// The record of `content` at `path` as an older parser derived it: no
/// observation and no reference, and under `title` when one is given.
fn old_record(path: &str, content: &str, stamp: FileStamp, title: Option<&str>) -> EngramRecord {
    let engram = crystalline_core::parse_engram(content).unwrap();
    let mut record = EngramRecord::from_engram(&engram, path, stamp);
    record.observations.clear();
    record.relations.clear();
    record.links.clear();
    if let Some(title) = title {
        record.title = title.to_string();
        record.permalink = title.to_string();
    }
    record
}

struct Start {
    tmp: tempfile::TempDir,
    engine: Arc<Engine>,
    embeds: tokio::sync::mpsc::UnboundedReceiver<()>,
}

/// An engine on `store` with the file domains `files`, each holding its
/// engrams, and the virtual domains `virtuals`, nothing synced yet.
async fn start(
    store: Arc<StoreLock<dyn Store>>,
    files: &[(&str, &[(&str, String)])],
    virtuals: &[&str],
) -> Start {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = GlobalConfig::default();
    for (name, engrams) in files {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (path, content) in *engrams {
            std::fs::write(dir.join(path), content).unwrap();
        }
        cfg.domains.insert(name.to_string(), DomainEntry::file(dir));
    }
    for name in virtuals {
        cfg.domains
            .insert(name.to_string(), DomainEntry::virtual_domain());
    }
    let config_path = tmp.path().join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let (tx, embeds) = tokio::sync::mpsc::unbounded_channel();
    let engine = Engine::new(store.clone(), cfg, None, Some(config_path)).with_embed_channel(tx);
    let engine = Arc::new(crate::support::as_this_machine(engine, &store).await);
    Start {
        tmp,
        engine,
        embeds,
    }
}

async fn generation(engine: &Engine, name: &str) -> u32 {
    let id = engine.reader().domain_id(name).await.unwrap().unwrap();
    engine.reader().parse_generation(id).await.unwrap()
}

/// Whether the engram has references and every one of them is bound.
async fn bound(engine: &Engine, domain: &str, permalink: &str) -> bool {
    let id = engine
        .reader()
        .lookup_id(domain, permalink)
        .await
        .unwrap()
        .unwrap();
    let refs = engine.reader().outbound_refs(id, None).await.unwrap();
    !refs.is_empty() && refs.iter().all(|r| r.resolved)
}

/// The start goes on while a domain is still compared: the walks are in and
/// bound across domains, an embed pass runs, and the reparse follows, with
/// what crosses domains bound again after it.
#[tokio::test]
async fn the_first_sync_goes_on_while_a_domain_is_reparsed() {
    let store: Arc<StoreLock<dyn Store>> =
        Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
    let one = text("staged", "- relates_to [[two:staged]]");
    let two = text("staged", "- [fact] the second one");
    let mut start = start(
        store.clone(),
        &[
            ("one", &[("staged.md", one.clone())]),
            ("two", &[("staged.md", two.clone())]),
        ],
        &["va", "vb"],
    )
    .await;
    let engine = start.engine.clone();
    engine.sync(None).await.unwrap();
    // `one` is compared before `two`, and `va` before `vb`: each reference is
    // new, and its target still has its old name when it is written.
    {
        let store = store.lock().await;
        for (name, content, title) in [("one", &one, None), ("two", &two, Some("before"))] {
            let id = store.domain_id(name).await.unwrap().unwrap();
            let stamp = store.file_stamps(id).await.unwrap()["staged.md"].clone();
            let record = old_record("staged.md", content, stamp, title);
            store.upsert_engram(id, &record).await.unwrap();
            store.set_parse_generation(id, 0).await.unwrap();
        }
        let from = text("staged", "- relates_to [[vb:staged]]");
        for (name, content, title) in [("va", &from, None), ("vb", &two, Some("before"))] {
            let id = store
                .upsert_domain(name, None, DomainKind::Virtual)
                .await
                .unwrap();
            let stamp = FileStamp {
                mtime: 1_700_000_000,
                size: content.len() as u64,
                sha256: crate::support::sha256_hex(content.as_bytes()),
            };
            let mut record = old_record("staged.md", content, stamp, title);
            record.content = content.clone();
            store.upsert_engram(id, &record).await.unwrap();
            store.set_parse_generation(id, 0).await.unwrap();
        }
    }
    for (name, target) in [("one", "two"), ("two", "one")] {
        std::fs::write(
            start.tmp.path().join(name).join("late.md"),
            text("late", &format!("- relates_to [[{target}:late]]")),
        )
        .unwrap();
    }
    let (entered, release) = engine.hold_next_reparse_until();

    let reparse = tokio::time::timeout(PATIENCE, engine.first_sync(false))
        .await
        .expect("the start waited for the reparse");

    tokio::time::timeout(PATIENCE, entered.notified())
        .await
        .expect("the reparse started");
    assert!(!reparse.is_finished());
    assert!(bound(&engine, "one", "late").await);
    assert!(bound(&engine, "two", "late").await);
    for name in ["one", "two", "va", "vb"] {
        assert_eq!(generation(&engine, name).await, 0, "{name} still waits");
    }
    engine.set_provider(Arc::new(crate::support::CountingEmbedder::new()));
    assert!(engine.embed_pending().await.unwrap() > 0);
    assert_eq!(engine.embedding_backlog().await.unwrap(), 0);
    while start.embeds.try_recv().is_ok() {}

    release.notify_one();
    tokio::time::timeout(PATIENCE, reparse)
        .await
        .expect("the reparse ends")
        .unwrap();

    for name in ["one", "two", "va", "vb"] {
        assert_eq!(generation(&engine, name).await, PARSE_GENERATION, "{name}");
    }
    assert!(
        bound(&engine, "one", "staged").await,
        "between file domains"
    );
    assert!(bound(&engine, "va", "staged").await, "between virtual ones");
    // The virtual engrams had no chunk before: the worker is asked.
    assert!(engine.embedding_backlog().await.unwrap() > 0);
    assert!(
        start.embeds.try_recv().is_ok(),
        "an embed pass is requested"
    );
}

/// A walk that ends in an error (here the database refuses what `two` writes)
/// ends the sync, and what was walked before it is reparsed all the same, the
/// virtual domains too: a domain that fails at every start would otherwise
/// keep all others on their old rows for good.
#[tokio::test]
async fn a_walk_that_ends_in_an_error_leaves_the_others_their_reparse() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("index.db");
    drop(TursoStore::open(&db).await.unwrap());
    {
        let database = turso::Builder::new_local(db.to_str().unwrap())
            .build()
            .await
            .unwrap();
        let conn = database.connect().unwrap();
        conn.execute(
            "CREATE TRIGGER refuse_two BEFORE UPDATE OF last_sync ON domain \
             WHEN NEW.name = 'two' BEGIN SELECT RAISE(ABORT, 'two is refused'); END",
            (),
        )
        .await
        .unwrap();
    }
    let store: Arc<StoreLock<dyn Store>> =
        Arc::new(StoreLock::new(TursoStore::open(&db).await.unwrap()));
    let engram = text("staged", "- [fact] what is there");
    let start = start(
        store.clone(),
        &[
            ("one", &[("staged.md", engram.clone())]),
            ("two", &[("staged.md", engram.clone())]),
        ],
        &["va"],
    )
    .await;
    let engine = start.engine.clone();
    let behind = async || {
        let store = store.lock().await;
        let va = store
            .upsert_domain("va", None, DomainKind::Virtual)
            .await
            .unwrap();
        let one = store.domain_id("one").await.unwrap().unwrap();
        for id in [one, va] {
            store.set_parse_generation(id, 0).await.unwrap();
        }
    };
    engine.sync(None).await.unwrap_err();

    behind().await;
    let error = engine.sync(None).await.unwrap_err().to_string();
    assert!(error.contains("sync of 'two' failed"), "{error}");
    for name in ["one", "va"] {
        assert_eq!(generation(&engine, name).await, PARSE_GENERATION, "{name}");
    }

    behind().await;
    let reparse = engine.first_sync(false).await;
    tokio::time::timeout(PATIENCE, reparse)
        .await
        .expect("the reparse ends")
        .unwrap();
    for name in ["one", "va"] {
        assert_eq!(generation(&engine, name).await, PARSE_GENERATION, "{name}");
    }
}

/// The vector of a text: its own, so one on the wrong chunk shows.
fn vector_of(text: &str) -> Vec<f32> {
    let sum = |step: usize| text.bytes().step_by(step).map(f32::from).sum::<f32>();
    vec![sum(1), sum(2), sum(3), 1.0]
}

/// Says that a call came, then waits until it may answer, and keeps every
/// text it was given.
struct HeldEmbedder {
    asked: tokio::sync::Notify,
    answer: tokio::sync::Semaphore,
    texts: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl EmbeddingProvider for HeldEmbedder {
    async fn embed(&self, texts: &[String]) -> crystalline_index::Result<Vec<Vec<f32>>> {
        self.texts.lock().unwrap().extend_from_slice(texts);
        self.asked.notify_one();
        self.answer.acquire().await.unwrap().forget();
        Ok(texts.iter().map(|t| vector_of(t)).collect())
    }

    fn model_id(&self) -> &str {
        "test-model"
    }

    fn dims(&self) -> usize {
        4
    }

    fn max_input_tokens(&self) -> usize {
        512
    }
}

/// An embed pass has the chunks of two engrams with the provider while the
/// reparse replaces the chunks of one. The vectors of the engram it leaves
/// alone land, embedded once. The replaced chunk's vector is dropped, never
/// put on another chunk, and the worker is asked for the new one.
async fn an_embed_pass_beside_a_reparse(store: Arc<StoreLock<dyn Store>>) {
    let again = text("moved", "- [fact] what it chunks again");
    let mut start = start(
        store.clone(),
        &[(
            "one",
            &[
                ("kept.md", text("kept", "What the reparse leaves alone.")),
                ("moved.md", again.clone()),
            ],
        )],
        &[],
    )
    .await;
    let engine = start.engine.clone();
    engine.sync(None).await.unwrap();
    let domain = engine.reader().domain_id("one").await.unwrap().unwrap();
    let id = |name: &'static str| {
        let engine = engine.clone();
        async move {
            let id = engine.reader().lookup_id("one", name).await.unwrap();
            id.unwrap()
        }
    };
    let (kept, moved) = (id("kept").await, id("moved").await);
    let pending = async || {
        let jobs = engine
            .reader()
            .chunks_needing_embedding(engine.model_id(), None, 100, None)
            .await
            .unwrap();
        jobs.into_iter()
            .map(|j| (j.engram_id, j.text))
            .collect::<Vec<_>>()
    };
    let chunks = pending().await;
    assert_eq!(chunks.len(), 2, "{chunks:?}");
    let text_of = |id: i64| chunks.iter().find(|(e, _)| *e == id).unwrap().1.clone();
    {
        // The older parser read a fact less in `moved` and had two chunks.
        let store = store.lock().await;
        let stamp = store.file_stamps(domain).await.unwrap()["moved.md"].clone();
        let record = old_record("moved.md", &again, stamp, None);
        store.upsert_engram(domain, &record).await.unwrap();
        let old: Vec<NewChunk> = [(0, "an older chunk".to_string()), (1, text_of(moved.0))]
            .into_iter()
            .map(|(seq, text)| NewChunk {
                seq,
                text_hash: crystalline_index::embed::fingerprint(engine.model_id(), &text),
                text,
            })
            .collect();
        store.replace_chunks(moved, &old).await.unwrap();
        store.set_parse_generation(domain, 0).await.unwrap();
    }
    let embedder = Arc::new(HeldEmbedder {
        asked: tokio::sync::Notify::new(),
        answer: tokio::sync::Semaphore::new(0),
        texts: Mutex::default(),
    });
    engine.set_provider(embedder.clone());
    let pass = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.embed_pending().await.unwrap() })
    };
    tokio::time::timeout(PATIENCE, embedder.asked.notified())
        .await
        .expect("the pass has its chunks with the provider");
    assert_eq!(embedder.texts.lock().unwrap().len(), 3);

    let reparse = engine.first_sync(false).await;
    tokio::time::timeout(PATIENCE, reparse)
        .await
        .expect("the reparse waits for no embed pass")
        .unwrap();
    assert_eq!(generation(&engine, "one").await, PARSE_GENERATION);
    assert!(
        start.embeds.try_recv().is_ok(),
        "an embed pass is requested"
    );

    embedder.answer.add_permits(100);
    pass.await.unwrap();
    // What the requested pass finds: the chunk that was replaced, alone.
    assert_eq!(pending().await, [(moved.0, text_of(moved.0))]);
    assert_eq!(engine.embed_pending().await.unwrap(), 1);
    assert_eq!(pending().await, []);

    let leads = engine
        .reader()
        .lead_vectors(domain, engine.model_id(), None)
        .await
        .unwrap();
    assert_eq!(leads.len(), 2);
    for lead in leads {
        assert_eq!(lead.vector, vector_of(&text_of(lead.engram_id.0)));
    }
    let texts = embedder.texts.lock().unwrap();
    let times = |id: i64| texts.iter().filter(|t| **t == text_of(id)).count();
    assert_eq!(times(kept.0), 1, "left alone, embedded once");
    assert_eq!(times(moved.0), 2, "its first vector had no chunk to go to");
}

#[tokio::test]
async fn an_embed_pass_beside_a_reparse_loses_no_vector_on_turso() {
    let store = TursoStore::open_in_memory().await.unwrap();
    an_embed_pass_beside_a_reparse(Arc::new(StoreLock::new(store))).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn an_embed_pass_beside_a_reparse_loses_no_vector_on_postgres() {
    let Some(scratch) = crate::support::scratch_schema("fs") else {
        return;
    };
    let store = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    an_embed_pass_beside_a_reparse(Arc::new(StoreLock::new(store))).await;
}

/// How many observations `staged.md` of domain `one` has in the index: none as
/// [`stage_behind`] leaves it, one after a reparse.
#[cfg(unix)]
async fn observations(engine: &Engine) -> usize {
    let id = engine.reader().domain_id("one").await.unwrap().unwrap();
    let paths = ["staged.md".to_string()];
    let rows = engine.reader().derived_rows(id, &paths).await.unwrap();
    rows[0].record.observations.len()
}

async fn stage_behind(store: &StoreLock<dyn Store>, content: &str) {
    let store = store.lock().await;
    let id = store.domain_id("one").await.unwrap().unwrap();
    let stamp = store.file_stamps(id).await.unwrap()["staged.md"].clone();
    let record = old_record("staged.md", content, stamp, None);
    store.upsert_engram(id, &record).await.unwrap();
    store.set_parse_generation(id, 0).await.unwrap();
}

/// A file that cannot be read keeps the domain from its stamp, and the syncs
/// that run on their own do not compare the whole domain again for it: for an
/// hour, or until the row of that file is gone from its path. A sync somebody
/// asks for compares.
#[cfg(unix)]
async fn a_domain_left_without_a_stamp_waits(store: Arc<StoreLock<dyn Store>>) {
    use std::os::unix::fs::PermissionsExt;
    let staged = text("staged", "- [fact] what is there");
    let start = start(
        store.clone(),
        &[(
            "one",
            &[
                ("staged.md", staged.clone()),
                ("locked.md", text("locked", "Nobody reads this.")),
            ],
        )],
        &[],
    )
    .await;
    let engine = &start.engine;
    engine.sync(None).await.unwrap();
    let locked = start.tmp.path().join("one/locked.md");
    let mode = |mode| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode));
    mode(0o000).unwrap();

    stage_behind(&store, &staged).await;
    engine.sync(None).await.unwrap();
    assert_eq!(observations(engine).await, 1, "the first one compares");
    assert_eq!(generation(engine, "one").await, 0);

    stage_behind(&store, &staged).await;
    engine.sync(None).await.unwrap();
    engine.sync(Some("one")).await.unwrap();
    assert_eq!(observations(engine).await, 0, "the next ones wait");

    engine.sync_with(Some("one"), false, false).await.unwrap();
    assert_eq!(observations(engine).await, 1, "somebody asked for it");
    assert_eq!(generation(engine, "one").await, 0);

    stage_behind(&store, &staged).await;
    engine.sync(None).await.unwrap();
    assert_eq!(observations(engine).await, 0, "and wait again");
    engine.end_reparse_waits();
    engine.sync(None).await.unwrap();
    assert_eq!(observations(engine).await, 1, "the hour is over");

    stage_behind(&store, &staged).await;
    mode(0o644).unwrap();
    std::fs::rename(&locked, start.tmp.path().join("one/moved.md")).unwrap();
    engine.sync(None).await.unwrap();
    assert_eq!(observations(engine).await, 1, "nothing is left at its path");
    assert_eq!(generation(engine, "one").await, PARSE_GENERATION);
}

#[cfg(unix)]
#[tokio::test]
async fn a_domain_left_without_a_stamp_waits_on_turso() {
    let store = TursoStore::open_in_memory().await.unwrap();
    a_domain_left_without_a_stamp_waits(Arc::new(StoreLock::new(store))).await;
}

#[cfg(all(unix, feature = "postgres"))]
#[tokio::test]
async fn a_domain_left_without_a_stamp_waits_on_postgres() {
    let Some(scratch) = crate::support::scratch_schema("fs") else {
        return;
    };
    let store = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    a_domain_left_without_a_stamp_waits(Arc::new(StoreLock::new(store))).await;
}

/// A file renamed on disk between the walk and the comparison holds the stamp.
/// The sync that moves its row compares at once and stamps.
#[tokio::test]
async fn a_rename_beside_a_reparse_is_compared_by_the_next_sync() {
    let store: Arc<StoreLock<dyn Store>> =
        Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
    let staged = text("staged", "- [fact] what is there");
    let start = start(
        store.clone(),
        &[("one", &[("staged.md", staged.clone())])],
        &[],
    )
    .await;
    let engine = start.engine.clone();
    engine.sync(None).await.unwrap();
    stage_behind(&store, &staged).await;
    let (entered, release) = engine.hold_next_reparse_until();
    let sync = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.sync(None).await.unwrap() })
    };
    tokio::time::timeout(PATIENCE, entered.notified())
        .await
        .expect("the reparse started");
    let one = start.tmp.path().join("one");
    std::fs::rename(one.join("staged.md"), one.join("moved.md")).unwrap();
    release.notify_one();
    sync.await.unwrap();
    assert_eq!(generation(&engine, "one").await, 0);

    engine.sync(None).await.unwrap();
    assert_eq!(generation(&engine, "one").await, PARSE_GENERATION);
}

/// A domain that cannot be looked up between its walk and its reparse is named
/// as failed, and the ones after it are reparsed.
#[tokio::test]
async fn a_failed_lookup_leaves_the_next_domains_their_reparse() {
    let store: Arc<StoreLock<dyn Store>> =
        Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
    let engram = text("staged", "- [fact] what is there");
    let files = [("staged.md", engram)];
    let start = start(
        store.clone(),
        &[("one", &files), ("three", &files), ("two", &files)],
        &[],
    )
    .await;
    let engine = Arc::try_unwrap(start.engine).ok().unwrap();
    let (engine, reads) = engine.with_counted_reads();
    let engine = Arc::new(engine);
    engine.sync(None).await.unwrap();
    {
        let store = store.lock().await;
        for name in ["one", "two", "three"] {
            let id = store.domain_id(name).await.unwrap().unwrap();
            store.set_parse_generation(id, 0).await.unwrap();
        }
    }
    let (entered, release) = engine.hold_next_reparse_until();
    let sync = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.sync(None).await })
    };
    tokio::time::timeout(PATIENCE, entered.notified())
        .await
        .expect("the reparse of `one` started");
    reads.fail_next("domain_id");
    release.notify_one();
    let result = sync.await.unwrap().expect("the sync goes on");
    let failed = result["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{result}");
    let mut stamped = Vec::new();
    for name in ["one", "two", "three"] {
        if generation(&engine, name).await == PARSE_GENERATION {
            stamped.push(name);
        }
    }
    assert_eq!(stamped.len(), 2, "{result}");
    assert!(!stamped.contains(&failed[0]["domain"].as_str().unwrap()));
}

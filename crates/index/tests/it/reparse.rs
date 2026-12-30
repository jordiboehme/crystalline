//! The once-per-parser-change reparse, on both backends: a domain whose rows
//! an older parser derived is compared by its next sync with what the parser
//! reads now (a file domain from its files, a virtual domain from the content
//! the database stores), engram by engram in batches. Only rows that differ
//! are written, no byte of a text changes, and the domain is stamped with the
//! current `PARSE_GENERATION` at the end; an interrupted run goes on where it
//! stopped, and a current domain is left alone.
//!
//! The "older parser" is staged by hand: the rows of a wrapped bullet are
//! rewritten to what the parser before generation 1 derived from it (the
//! first physical line only, no tag from the continuation line, no wrapped
//! relation) and the domain's generation is set back to 0, which is exactly
//! what an upgraded index holds. Turso (in-memory) always runs; Postgres runs
//! when `CRYSTALLINE_TEST_POSTGRES_URL` is set.

use std::path::Path;
use std::sync::Arc;

use crystalline_core::{PARSE_GENERATION, parse_engram};
use crystalline_index::{
    ChunkParams, ChunkTable, DomainId, DomainKind, EmbeddingRow, EngramRecord, FileStamp, NewChunk,
    Reparse, ReparseStore, Reparsed, Store, StoreLock, SyncReport, TursoStore, apply_scan,
    reparse::{Pace, ReparseSeam, ReparseStep},
    scan_paths, sync_domain_with,
};

// --- fixtures ------------------------------------------------------------------

/// An engram with a wrapped observation whose tag sits on its continuation
/// line, and a wrapped relation whose target sits on its continuation line.
const WRAPPED: &str = "---\ntype: engram\ntitle: Wrapped\npermalink: wrapped\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Wrapped\n\nThe pump rules, written the way people write them.\n\n- [fact] the purge runs before every mix swap,\n  which is why the swap waits for night #purge\n- relates_to\n  [[other]]\n";

const OTHER: &str = "---\ntype: engram\ntitle: Other\npermalink: other\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Other\n\nThe other side of the relation, with enough text to stand.\n";

fn params() -> ChunkParams {
    ChunkParams::default()
}

/// The reparse of a store the test holds, `root` the folder of a file domain.
fn reparse<'a>(
    store: &'a dyn Store,
    name: &'a str,
    domain: DomainId,
    root: Option<&'a Path>,
    chunk_params: &'a ChunkParams,
) -> Reparse<'a, dyn Store + 'a> {
    Reparse {
        store: ReparseStore::Held(store),
        name,
        domain,
        root,
        chunk_params,
        walker: None,
    }
}

/// Run the reparse of a virtual domain and answer what it did.
async fn reparse_virtual(store: &dyn Store, domain: DomainId) -> (Option<Reparsed>, SyncReport) {
    let mut report = SyncReport::default();
    let run = reparse(store, "v", domain, None, &params())
        .run(&mut report)
        .await
        .unwrap();
    (run, report)
}

fn done(checked: usize, rewritten: usize) -> Option<Reparsed> {
    Some(Reparsed {
        checked,
        rewritten,
        stamped: true,
        left_out: Vec::new(),
    })
}

/// What the parser before generation 1 derived from [`WRAPPED`]: the
/// observation is its first physical line with no tag, and the relation
/// bullet, `relates_to` alone on its line, is no relation at all.
fn fragment_record(content: &str, path: &str, stamp: FileStamp) -> EngramRecord {
    let engram = parse_engram(content).unwrap();
    let mut record = EngramRecord::from_engram(&engram, path, stamp);
    assert_eq!(record.observations.len(), 1, "the fixture holds one bullet");
    record.observations[0].content = "the purge runs before every mix swap,".to_string();
    record.observations[0].tags.clear();
    record.relations.clear();
    record
}

/// How many observations carry `#purge`, and how many `relates_to` relations
/// the domain holds: zero and zero for the fragment rows, one and one once the
/// wrapped bullets are read whole.
async fn wrapped_counts(store: &dyn Store, domain: &str) -> (i64, i64) {
    let vocab = store.vocabulary(Some(domain), None).await.unwrap();
    let purge = vocab
        .tags
        .iter()
        .find(|t| t.name == "purge")
        .map(|t| t.observations)
        .unwrap_or(0);
    let relates = vocab
        .relation_types
        .iter()
        .find(|r| r.name == "relates_to")
        .map(|r| r.count)
        .unwrap_or(0);
    (purge, relates)
}

async fn generation(store: &dyn Store, domain: DomainId) -> u32 {
    store.parse_generation(domain).await.unwrap()
}

/// A file domain synced by the current parser, then staged as an index an
/// older parser built: the wrapped engram's rows are the fragments and the
/// generation is 0. The stamp stays the one of the file on disk, so the
/// mtime-and-size prefilter sees nothing to do and only the generation can
/// make the sync look again.
async fn staged_file_domain(store: &dyn Store, root: &Path) -> DomainId {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(root.join("wrapped.md"), WRAPPED).unwrap();
    std::fs::write(root.join("other.md"), OTHER).unwrap();
    sync_domain_with(store, "d", root, &params()).await.unwrap();
    let domain = store
        .upsert_domain("d", Some(&root.to_string_lossy()), DomainKind::File)
        .await
        .unwrap();
    assert_eq!(
        generation(store, domain).await,
        PARSE_GENERATION,
        "a domain row created now starts at the current generation"
    );
    assert_eq!(wrapped_counts(store, "d").await, (1, 1));

    let stamp = store.file_stamps(domain).await.unwrap()["wrapped.md"].clone();
    store
        .upsert_engram(domain, &fragment_record(WRAPPED, "wrapped.md", stamp))
        .await
        .unwrap();
    store.set_parse_generation(domain, 0).await.unwrap();
    assert_eq!(
        wrapped_counts(store, "d").await,
        (0, 0),
        "staged as fragments"
    );
    domain
}

// --- file domain -----------------------------------------------------------------

/// The upgrade, on a file domain: the next plain sync compares every engram
/// once and rewrites the wrapped one, whose bullets become one observation and
/// one relation, the files keep every byte and the domain is stamped current.
async fn a_file_domain_behind_is_reparsed_by_its_next_sync(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = staged_file_domain(&*store, &root).await;

    let report = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(report.updated, 1, "only the wrapped engram: {report:?}");
    assert_eq!(report.unchanged, 1, "{report:?}");
    let changed: Vec<&str> = report.changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(changed, ["wrapped.md"]);
    assert_eq!(wrapped_counts(&*store, "d").await, (1, 1));
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
    assert_eq!(
        std::fs::read_to_string(root.join("wrapped.md")).unwrap(),
        WRAPPED,
        "the file is byte for byte what it was"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("other.md")).unwrap(),
        OTHER
    );

    // Done once: the next sync is the ordinary no-op again.
    let again = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(again.updated, 0, "{again:?}");
    assert_eq!(again.unchanged, 2, "{again:?}");
}

/// A run that dies before its commit leaves the old generation, so the next
/// sync does the whole reparse again. The interruption is the one the reindex
/// suite injects: the domain's root cannot be walked.
async fn an_interrupted_file_reparse_repeats_on_the_next_sync(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = staged_file_domain(&*store, &root).await;

    let aside = tmp.path().join("aside");
    std::fs::rename(&root, &aside).unwrap();
    sync_domain_with(&*store, "d", &root, &params())
        .await
        .expect_err("the walk fails");
    assert_eq!(
        generation(&*store, domain).await,
        0,
        "nothing completed, so nothing was stamped"
    );
    assert_eq!(wrapped_counts(&*store, "d").await, (0, 0));

    std::fs::rename(&aside, &root).unwrap();
    sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(wrapped_counts(&*store, "d").await, (1, 1));
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
}

/// A domain at the current generation is never compared: the sync is the
/// ordinary prefiltered one, so rows nothing changed stay as they are, even
/// the staged fragments here.
async fn a_current_file_domain_is_not_reparsed(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = staged_file_domain(&*store, &root).await;
    store
        .set_parse_generation(domain, PARSE_GENERATION)
        .await
        .unwrap();

    let report = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(report.updated, 0, "{report:?}");
    assert_eq!(report.unchanged, 2, "{report:?}");
    assert_eq!(
        wrapped_counts(&*store, "d").await,
        (0, 0),
        "nothing was reparsed"
    );
}

// --- virtual domain ----------------------------------------------------------------

/// A virtual domain as an older parser left it: both engrams stored with their
/// full markdown, the wrapped one with the fragment rows, generation 0.
async fn staged_virtual_domain(store: &dyn Store) -> DomainId {
    let domain = store
        .upsert_domain("v", None, DomainKind::Virtual)
        .await
        .unwrap();
    assert_eq!(generation(store, domain).await, PARSE_GENERATION);
    for (path, text, fragment) in [("wrapped.md", WRAPPED, true), ("other.md", OTHER, false)] {
        let stamp = FileStamp {
            mtime: 1_700_000_000,
            size: text.len() as u64,
            sha256: sha256(text),
        };
        let mut record = if fragment {
            fragment_record(text, path, stamp)
        } else {
            EngramRecord::from_engram(&parse_engram(text).unwrap(), path, stamp)
        };
        record.content = text.to_string();
        store.upsert_engram(domain, &record).await.unwrap();
    }
    store.resolve_pending_relations(domain).await.unwrap();
    store.set_parse_generation(domain, 0).await.unwrap();
    assert_eq!(
        wrapped_counts(store, "v").await,
        (0, 0),
        "staged as fragments"
    );
    domain
}

fn sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    crystalline_index::hex_lower(&Sha256::digest(text.as_bytes()))
}

/// The upgrade, on a virtual domain: every engram is reparsed from its stored
/// content, which stays byte for byte what it was, checksum and modification
/// time included, and the domain is stamped current. A second call is a no-op.
async fn a_virtual_domain_behind_is_reparsed_from_its_stored_content(
    store: Arc<StoreLock<dyn Store>>,
) {
    let store = store.lock().await;
    let domain = staged_virtual_domain(&*store).await;
    let before = store.all_engram_contents(domain).await.unwrap();
    let stamps_before = store.file_stamps(domain).await.unwrap();

    let (run, report) = reparse_virtual(&*store, domain).await;
    assert_eq!(run, done(2, 1));
    assert_eq!(report.changes.len(), 1, "{report:?}");
    assert_eq!(wrapped_counts(&*store, "v").await, (1, 1));
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);

    let after = store.all_engram_contents(domain).await.unwrap();
    let pairs = |rows: &[crystalline_index::StoredEngram]| {
        rows.iter()
            .map(|r| (r.path.clone(), r.content.clone(), r.sha256.clone(), r.id))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pairs(&after),
        pairs(&before),
        "every stored document, checksum and id is what it was"
    );
    assert_eq!(after[1].content, WRAPPED);
    assert_eq!(
        store.file_stamps(domain).await.unwrap(),
        stamps_before,
        "no modification time moved"
    );

    assert_eq!(
        reparse_virtual(&*store, domain).await.0,
        None,
        "a current domain is not reparsed again"
    );
}

/// A row the index refuses is left as it is and named once, and the domain is
/// stamped: comparing it again would refuse it again. The refusal is a
/// permalink collision: the wrapped engram's stored document claims the other
/// engram's permalink, which its stored row (written by hand) did not.
async fn a_refused_row_does_not_hold_the_stamp(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let domain = store
        .upsert_domain("v", None, DomainKind::Virtual)
        .await
        .unwrap();
    let clash = WRAPPED.replace("permalink: wrapped", "permalink: other");
    for (path, text, permalink) in [
        ("a-first.md", OTHER, None),
        ("b-wrapped.md", clash.as_str(), Some("wrapped")),
    ] {
        let stamp = FileStamp {
            mtime: 1_700_000_000,
            size: text.len() as u64,
            sha256: sha256(text),
        };
        let mut record = if permalink.is_some() {
            fragment_record(text, path, stamp)
        } else {
            EngramRecord::from_engram(&parse_engram(text).unwrap(), path, stamp)
        };
        if let Some(p) = permalink {
            record.permalink = p.to_string();
        }
        record.content = text.to_string();
        store.upsert_engram(domain, &record).await.unwrap();
    }
    store.set_parse_generation(domain, 0).await.unwrap();

    let (run, report) = reparse_virtual(&*store, domain).await;
    assert_eq!(run, done(2, 0), "{report:?}");
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.failed[0].0, "b-wrapped.md");
    assert_eq!(report.unread, 0, "{report:?}");
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
    assert_eq!(
        wrapped_counts(&*store, "v").await,
        (0, 0),
        "the rows are the ones from before the run"
    );
    assert_eq!(
        reparse_virtual(&*store, domain).await.0,
        None,
        "the next sync compares nothing"
    );
}

/// A collision that is a matter of order: the first engram's text claims the
/// permalink the last one's row still holds and gives up in a later batch. The
/// refused row is tried again after the last batch and is right then.
async fn a_refused_row_is_tried_again(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let domain = store
        .upsert_domain("v", None, DomainKind::Virtual)
        .await
        .unwrap();
    for (path, permalink, stored) in [
        ("a.md", "wanted", "a-old"),
        ("b.md", "b", "b"),
        ("c.md", "c", "wanted"),
    ] {
        let text = WRAPPED.replace("permalink: wrapped", &format!("permalink: {permalink}"));
        let stamp = FileStamp {
            mtime: 1_700_000_000,
            size: text.len() as u64,
            sha256: sha256(&text),
        };
        let mut record = EngramRecord::from_engram(&parse_engram(&text).unwrap(), path, stamp);
        record.permalink = stored.to_string();
        record.content = text;
        store.upsert_engram(domain, &record).await.unwrap();
    }
    store.set_parse_generation(domain, 0).await.unwrap();

    let mut report = SyncReport::default();
    let run = reparse(&*store, "v", domain, None, &params())
        .run_with(&mut report, 1, &|_| Box::pin(async {}))
        .await
        .unwrap();
    assert_eq!(run, done(3, 2), "{report:?}");
    assert_eq!(report.failed, [], "{report:?}");
    for (permalink, path) in [("wanted", "a.md"), ("b", "b.md"), ("c", "c.md")] {
        let found = store.find_engram("v", permalink).await.unwrap().unwrap();
        assert_eq!(found.path, path);
    }
}

/// A folder that is gone reads like a domain whose every file was deleted, so
/// nothing was compared and nothing is stamped.
async fn a_folder_that_is_gone_is_not_stamped(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = staged_file_domain(&*store, &root).await;
    std::fs::rename(&root, tmp.path().join("aside")).unwrap();
    reparse(&*store, "d", domain, Some(&root), &params())
        .run(&mut SyncReport::default())
        .await
        .expect_err("there is nothing to compare with");
    assert_eq!(generation(&*store, domain).await, 0);
}

// --- generation 10: heading fragments ---------------------------------------------

const LINKER: &str = "---\ntype: engram\ntitle: Linker\npermalink: linker\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Linker\n\nSee [[b#setup]] and [[C# Basics]] for the details here.\n";

const BEE: &str = "---\ntype: engram\ntitle: B\npermalink: b\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# B\n\n## Setup\n\nThe steps.\n";

const C_BASICS: &str = "---\ntype: engram\ntitle: C# Basics\npermalink: c-basics\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# C# Basics\n\nThe language.\n";

/// The engrams `linker` links to, by id, the way the graph reads them.
async fn linked_ids(store: &dyn Store, linker: crystalline_index::EngramId) -> Vec<i64> {
    let slice = store.neighbors(&[linker], 1, None).await.unwrap();
    let mut ids: Vec<i64> = slice
        .edges
        .iter()
        .filter(|e| e.from == linker)
        .map(|e| e.to.0)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// An index built by generation 9 read `[[b#setup]]` as the target `b#setup`,
/// which nothing answers, and `[[C# Basics]]` as the title it is. The next
/// sync reparses: the fragment link binds to `b`, and the title link still
/// binds to the same engram.
async fn a_heading_fragment_link_resolves_after_the_reparse(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("linker.md"), LINKER).unwrap();
    std::fs::write(root.join("b.md"), BEE).unwrap();
    std::fs::write(root.join("c-basics.md"), C_BASICS).unwrap();
    sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    let domain = store
        .upsert_domain("d", Some(&root.to_string_lossy()), DomainKind::File)
        .await
        .unwrap();
    let linker = store.lookup_id("d", "linker").await.unwrap().unwrap();
    let b = store.lookup_id("d", "b").await.unwrap().unwrap();
    let c_basics = store.lookup_id("d", "c-basics").await.unwrap().unwrap();

    // Staged as generation 9 wrote it: the `#` and all in the target.
    let stamp = store.file_stamps(domain).await.unwrap()["linker.md"].clone();
    let mut record = EngramRecord::from_engram(&parse_engram(LINKER).unwrap(), "linker.md", stamp);
    assert_eq!(record.links.len(), 2, "{:?}", record.links);
    for link in &mut record.links {
        let whole = link.to_whole.take().unwrap();
        link.to_target = whole.clone();
        link.to_raw = whole;
    }
    store.upsert_engram(domain, &record).await.unwrap();
    store.resolve_pending_links(domain).await.unwrap();
    store.set_parse_generation(domain, 9).await.unwrap();
    let refs = store.outbound_refs(linker, None).await.unwrap();
    let resolved: Vec<(&str, bool)> = refs
        .iter()
        .map(|r| (r.to_target.as_str(), r.resolved))
        .collect();
    assert_eq!(resolved, vec![("b#setup", false), ("C# Basics", true)]);
    assert_eq!(linked_ids(&*store, linker).await, vec![c_basics.0]);

    let report = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(report.updated, 1, "the linker alone: {report:?}");
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
    let linker = store.lookup_id("d", "linker").await.unwrap().unwrap();
    let refs = store.outbound_refs(linker, None).await.unwrap();
    assert!(refs.iter().all(|r| r.resolved), "{refs:?}");
    let mut want = vec![b.0, c_basics.0];
    want.sort_unstable();
    assert_eq!(linked_ids(&*store, linker).await, want);
}

/// An engram whose text starts a line with inline code in three backticks,
/// above its observation.
const INLINE_CODE: &str = "---\ntype: engram\ntitle: Build\npermalink: build\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Build\n\n```make``` builds it, and the rest of the page follows.\n\n- [fact] the build needs a clean tree #purge\n";

/// An index built by generation 12 read the inline code as the start of a
/// code block that never ends, so it holds no observation. The next sync
/// reparses and has it.
async fn an_observation_below_inline_code_is_there_after_the_reparse(
    store: Arc<StoreLock<dyn Store>>,
) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("build.md"), INLINE_CODE).unwrap();
    sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    let domain = store
        .upsert_domain("d", Some(&root.to_string_lossy()), DomainKind::File)
        .await
        .unwrap();

    // Staged as generation 12 wrote it: nothing below the inline code.
    let stamp = store.file_stamps(domain).await.unwrap()["build.md"].clone();
    let engram = parse_engram(INLINE_CODE).unwrap();
    let mut record = EngramRecord::from_engram(&engram, "build.md", stamp);
    record.observations.clear();
    store.upsert_engram(domain, &record).await.unwrap();
    store.set_parse_generation(domain, 12).await.unwrap();
    assert_eq!(wrapped_counts(&*store, "d").await, (0, 0));

    let report = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(report.updated, 1, "the file was reparsed: {report:?}");
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
    assert_eq!(wrapped_counts(&*store, "d").await, (1, 0));
}

// --- backend runner ------------------------------------------------------------

macro_rules! parity {
    ($name:ident, $body:path) => {
        #[tokio::test]
        async fn $name() {
            {
                let store = TursoStore::open_in_memory().await.unwrap();
                let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(store));
                $body(store).await;
            }
            #[cfg(feature = "postgres")]
            {
                if let Some(scratch) = crate::pg::scratch("rp") {
                    let pg = crystalline_index::PostgresStore::open_in_schema(
                        scratch.url(),
                        scratch.name(),
                    )
                    .await
                    .expect("open the postgres test schema");
                    let store: Arc<StoreLock<dyn Store>> = Arc::new(StoreLock::new(pg));
                    $body(store).await;
                }
            }
        }
    };
}

parity!(
    file_domain_behind_is_reparsed_by_its_next_sync,
    a_file_domain_behind_is_reparsed_by_its_next_sync
);
parity!(
    interrupted_file_reparse_repeats_on_the_next_sync,
    an_interrupted_file_reparse_repeats_on_the_next_sync
);
parity!(
    current_file_domain_is_not_reparsed,
    a_current_file_domain_is_not_reparsed
);
parity!(
    virtual_domain_behind_is_reparsed_from_its_stored_content,
    a_virtual_domain_behind_is_reparsed_from_its_stored_content
);
parity!(
    refused_row_does_not_hold_the_stamp,
    a_refused_row_does_not_hold_the_stamp
);
parity!(refused_row_is_tried_again, a_refused_row_is_tried_again);
parity!(
    folder_that_is_gone_is_not_stamped,
    a_folder_that_is_gone_is_not_stamped
);
parity!(
    heading_fragment_link_resolves_after_the_reparse,
    a_heading_fragment_link_resolves_after_the_reparse
);
parity!(
    observation_below_inline_code_is_there_after_the_reparse,
    an_observation_below_inline_code_is_there_after_the_reparse
);

// --- fix round 1 -------------------------------------------------------------------

/// A reparse that could not read one file has not compared the whole domain:
/// the unreadable file keeps the rows an older parser derived, so the domain
/// stays behind and the next sync compares again. Without this, a file unreadable during the upgrade sync would keep its old rows for
/// good, since a permission fix moves neither its mtime nor its size. Unix
/// only: the test makes the file unreadable through its permission bits.
#[cfg(unix)]
async fn an_unreadable_file_leaves_the_domain_behind(store: Arc<StoreLock<dyn Store>>) {
    use std::os::unix::fs::PermissionsExt;
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = staged_file_domain(&*store, &root).await;
    let other = root.join("other.md");
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o000)).unwrap();

    let report = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(
        report.updated, 1,
        "the readable one is right now: {report:?}"
    );
    assert_eq!(
        generation(&*store, domain).await,
        0,
        "a reparse that missed a file does not stamp"
    );

    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o644)).unwrap();
    let report = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.updated, 0, "the rest was right already: {report:?}");
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
}

/// A targeted pass (the watcher's) parses only the paths it was handed, so it
/// never stamps the domain, even when it reparses a file of a domain behind.
async fn a_targeted_pass_never_stamps(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = staged_file_domain(&*store, &root).await;
    std::fs::write(
        root.join("wrapped.md"),
        format!("{WRAPPED}- [fact] one more line\n"),
    )
    .unwrap();

    let snapshot = store.file_stamps(domain).await.unwrap();
    let scan = scan_paths(
        "d",
        &root,
        snapshot,
        vec!["wrapped.md".to_string()],
        &params(),
    )
    .await;
    let report = apply_scan(&*store, domain, scan).await.unwrap();
    assert_eq!(report.updated, 1, "{report:?}");
    assert_eq!(
        wrapped_counts(&*store, "d").await,
        (1, 1),
        "the file it read"
    );
    assert_eq!(
        generation(&*store, domain).await,
        0,
        "one file is not the domain"
    );
}

/// The compare-and-swap the virtual reparse writes through: a row whose
/// stored content moved on since the caller read it is refused, and the newer
/// content stays. On Turso the store is the only writer, so this is the
/// sequential case; the Postgres race below is the concurrent one.
async fn a_stale_compare_keeps_the_newer_content(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let domain = staged_virtual_domain(&*store).await;
    let old = store
        .all_engram_contents(domain)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.path == "wrapped.md")
        .unwrap();
    let newer = WRAPPED.replace("written the way", "now written the way");
    let mut record = EngramRecord::from_engram(
        &parse_engram(&newer).unwrap(),
        "wrapped.md",
        FileStamp {
            mtime: 1_700_000_100,
            size: newer.len() as u64,
            sha256: sha256(&newer),
        },
    );
    record.content = newer.clone();
    store.upsert_engram(domain, &record).await.unwrap();

    // What a reparse that read the row before that write would write back.
    let mut stale = EngramRecord::from_engram(
        &parse_engram(&old.content).unwrap(),
        "wrapped.md",
        FileStamp {
            mtime: 1_700_000_000,
            size: old.content.len() as u64,
            sha256: old.sha256.clone(),
        },
    );
    stale.content = old.content.clone();
    let tx = store.begin().await.unwrap();
    let err = store
        .upsert_engram_checked(domain, &stale, Some(&old.sha256))
        .await
        .expect_err("the row moved on");
    tx.rollback().await.unwrap();
    assert!(
        matches!(err, crystalline_index::IndexError::StaleEdit { .. }),
        "{err}"
    );
    assert_eq!(
        store
            .engram_content(domain, "wrapped.md")
            .await
            .unwrap()
            .as_deref(),
        Some(newer.as_str())
    );
}

#[cfg(unix)]
parity!(
    unreadable_file_leaves_the_domain_behind,
    an_unreadable_file_leaves_the_domain_behind
);
parity!(targeted_pass_never_stamps, a_targeted_pass_never_stamps);
parity!(
    stale_compare_keeps_the_newer_content,
    a_stale_compare_keeps_the_newer_content
);

/// After a sync whose stamp was refused: the domain is still behind, and the
/// rows the run rewrote before it are right and stay.
async fn assert_behind_with_its_rows(store: &dyn Store, domain: DomainId) {
    assert_eq!(generation(store, domain).await, 0, "nothing was stamped");
    assert_eq!(
        wrapped_counts(store, "d").await,
        (1, 1),
        "the batch committed on its own"
    );
}

/// The next sync with the stamp allowed again finds nothing to write.
async fn assert_only_stamps(store: &dyn Store, root: &Path, domain: DomainId) {
    let report = sync_domain_with(store, "d", root, &params()).await.unwrap();
    assert_eq!(report.updated, 0, "{report:?}");
    assert_eq!(wrapped_counts(store, "d").await, (1, 1));
    assert_eq!(generation(store, domain).await, PARSE_GENERATION);
}

/// A reparse whose stamp is refused, a trigger standing in for a crash
/// between the rows and the stamp, keeps the rows it wrote, and the next sync
/// has only the stamp left. Turso: the trigger is set up through a connection of its
/// own while no store holds the file.
#[tokio::test]
async fn a_refused_stamp_keeps_the_rows_and_the_next_sync_stamps_on_turso() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("index.db");
    let root = tmp.path().join("d");
    let domain = {
        let store = TursoStore::open(&db).await.unwrap();
        staged_file_domain(&store, &root).await
    };
    let raw = async |sql: &str| {
        let database = turso::Builder::new_local(db.to_str().unwrap())
            .build()
            .await
            .unwrap();
        database.connect().unwrap().execute(sql, ()).await.unwrap();
    };
    raw(
        "CREATE TRIGGER refuse_stamp BEFORE UPDATE OF parse_generation ON domain \
         WHEN NEW.parse_generation > 0 BEGIN SELECT RAISE(ABORT, 'stamp refused'); END",
    )
    .await;
    {
        let store = TursoStore::open(&db).await.unwrap();
        sync_domain_with(&store, "d", &root, &params())
            .await
            .expect_err("the stamp is refused");
        assert_behind_with_its_rows(&store, domain).await;
    }
    raw("DROP TRIGGER refuse_stamp").await;
    let store = TursoStore::open(&db).await.unwrap();
    assert_only_stamps(&store, &root, domain).await;
}

/// The same on Postgres, with the trigger set up over a plain connection to
/// the store's schema.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_refused_stamp_keeps_the_rows_and_the_next_sync_stamps_on_postgres() {
    use sqlx::Connection;
    let Some(scratch) = crate::pg::scratch("rp") else {
        return;
    };
    let store = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = staged_file_domain(&store, &root).await;
    let schema = scratch.name();
    let mut raw = sqlx::PgConnection::connect(scratch.url()).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "SET search_path TO {schema}, public; \
         CREATE FUNCTION refuse_stamp() RETURNS trigger AS $$ BEGIN \
           IF NEW.parse_generation > 0 THEN RAISE EXCEPTION 'stamp refused'; END IF; \
           RETURN NEW; END $$ LANGUAGE plpgsql; \
         CREATE TRIGGER refuse_stamp BEFORE UPDATE OF parse_generation ON domain \
           FOR EACH ROW EXECUTE FUNCTION refuse_stamp();"
    )))
    .execute(&mut raw)
    .await
    .unwrap();

    sync_domain_with(&store, "d", &root, &params())
        .await
        .expect_err("the stamp is refused");
    assert_behind_with_its_rows(&store, domain).await;

    sqlx::raw_sql("DROP TRIGGER refuse_stamp ON domain")
        .execute(&mut raw)
        .await
        .unwrap();
    assert_only_stamps(&store, &root, domain).await;
}

/// Two instances on one Postgres schema: B holds an uncommitted write of a
/// virtual engram while A, a reparse that read the row before it, writes the
/// old text back through the compare-and-swap. A waits for B's row lock, then
/// finds the row moved on and is refused, and B's text is what stays. Under
/// READ COMMITTED a compare that only read the row would have passed and
/// overwritten B's write once it committed.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_concurrent_write_survives_the_reparse_on_postgres() {
    use crystalline_index::ReadStore;
    let Some(scratch) = crate::pg::scratch("rp") else {
        return;
    };
    let a = Arc::new(
        crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
            .await
            .unwrap(),
    );
    let b = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let domain = staged_virtual_domain(&*a).await;
    let old = a
        .all_engram_contents(domain)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.path == "wrapped.md")
        .unwrap();
    let record_of = |text: &str, mtime: i64| {
        let mut record = EngramRecord::from_engram(
            &parse_engram(text).unwrap(),
            "wrapped.md",
            FileStamp {
                mtime,
                size: text.len() as u64,
                sha256: sha256(text),
            },
        );
        record.content = text.to_string();
        record
    };

    // B's write, held open.
    let newer = WRAPPED.replace("written the way", "now written the way");
    let b_tx = b.begin().await.unwrap();
    b.upsert_engram(domain, &record_of(&newer, 1_700_000_100))
        .await
        .unwrap();

    // A's reparse of the row it read before B's write.
    let stale = record_of(&old.content, 1_700_000_000);
    let expected = old.sha256.clone();
    let writer = Arc::clone(&a);
    let reparse = tokio::spawn(async move {
        let writer_tx = writer.begin().await.unwrap();
        let outcome = writer
            .upsert_engram_checked(domain, &stale, Some(&expected))
            .await;
        match &outcome {
            Ok(_) => writer_tx.commit().await.unwrap(),
            Err(_) => writer_tx.rollback().await.unwrap(),
        }
        outcome
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!reparse.is_finished(), "A waits for B's row lock");
    b_tx.commit().await.unwrap();

    let outcome = reparse.await.unwrap();
    assert!(
        matches!(
            outcome,
            Err(crystalline_index::IndexError::StaleEdit { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(
        a.engram_content(domain, "wrapped.md")
            .await
            .unwrap()
            .as_deref(),
        Some(newer.as_str()),
        "B's write is what stays"
    );
}

// --- fix round 2 -------------------------------------------------------------------

/// A virtual engram another writer deletes after the reparse read it stays
/// deleted: the reparse rewrites rows, it never inserts one. `other` is the
/// second writer: the same store on Turso, a second store on the same schema on
/// Postgres.
async fn a_row_deleted_during_the_reparse_stays_deleted(store: &dyn Store, other: &dyn Store) {
    let domain = staged_virtual_domain(store).await;
    let seam = |step: ReparseStep| -> ReparseSeam<'_> {
        Box::pin(async move {
            if step == ReparseStep::Read(0) {
                other.delete_engram(domain, "wrapped.md").await.unwrap();
            }
        })
    };
    let mut report = SyncReport::default();
    let run = reparse(store, "v", domain, None, &params())
        .run_with(&mut report, 256, &seam)
        .await
        .unwrap();
    assert_eq!(
        run,
        done(2, 0),
        "the deleted engram is left to its deletion"
    );
    assert!(report.changes.is_empty(), "{report:?}");
    assert_eq!(
        store.engram_content(domain, "wrapped.md").await.unwrap(),
        None,
        "the deletion stands"
    );
    assert_eq!(generation(store, domain).await, PARSE_GENERATION);
}

/// An edit that lands between the reparse's list of the domain and its read
/// of the rows leaves a row whose checksum is the checksum of the text it
/// holds, so a later guarded edit against that checksum is accepted.
async fn a_row_edited_between_the_reads_keeps_a_true_checksum(
    store: &dyn Store,
    other: &dyn Store,
) {
    let domain = staged_virtual_domain(store).await;
    let newer = WRAPPED.replace("written the way", "now written the way");
    let seam = |step: ReparseStep| -> ReparseSeam<'_> {
        let newer = newer.clone();
        Box::pin(async move {
            if step == ReparseStep::Listed {
                let mut record = EngramRecord::from_engram(
                    &parse_engram(&newer).unwrap(),
                    "wrapped.md",
                    FileStamp {
                        mtime: 1_700_000_100,
                        size: newer.len() as u64,
                        sha256: sha256(&newer),
                    },
                );
                record.content = newer.clone();
                other.upsert_engram(domain, &record).await.unwrap();
            }
        })
    };
    reparse(store, "v", domain, None, &params())
        .run_with(&mut SyncReport::default(), 256, &seam)
        .await
        .unwrap();
    let row = store
        .all_engram_contents(domain)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.path == "wrapped.md")
        .unwrap();
    assert_eq!(row.content, newer);
    assert_eq!(row.sha256, sha256(&newer), "the checksum is the text's own");

    let next = format!("{newer}- [fact] a later edit\n");
    let mut record = EngramRecord::from_engram(
        &parse_engram(&next).unwrap(),
        "wrapped.md",
        FileStamp {
            mtime: 1_700_000_200,
            size: next.len() as u64,
            sha256: sha256(&next),
        },
    );
    record.content = next.clone();
    store
        .upsert_engram_checked(domain, &record, Some(&row.sha256))
        .await
        .expect("a guarded edit against the row's own checksum");
}

#[tokio::test]
async fn row_deleted_during_the_reparse_stays_deleted_on_turso() {
    let store = TursoStore::open_in_memory().await.unwrap();
    a_row_deleted_during_the_reparse_stays_deleted(&store, &store).await;
}

#[tokio::test]
async fn row_edited_between_the_reads_keeps_a_true_checksum_on_turso() {
    let store = TursoStore::open_in_memory().await.unwrap();
    a_row_edited_between_the_reads_keeps_a_true_checksum(&store, &store).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn row_deleted_during_the_reparse_stays_deleted_on_postgres() {
    let Some(scratch) = crate::pg::scratch("rp") else {
        return;
    };
    let a = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let b = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    a_row_deleted_during_the_reparse_stays_deleted(&a, &b).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn row_edited_between_the_reads_keeps_a_true_checksum_on_postgres() {
    let Some(scratch) = crate::pg::scratch("rp") else {
        return;
    };
    let a = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let b = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    a_row_edited_between_the_reads_keeps_a_true_checksum(&a, &b).await;
}

// --- the comparison ----------------------------------------------------------------

const MANIFEST: &str = "---\ntype: manifest\ntitle: D\npermalink: manifest\ntags: [manifest]\nstatus: stable\nreflection: on\ntag_aliases:\n  pumps: pump\n---\n\n# D\n\n## Scope\n\n- pumps\n\n## When to Use\n\n- pump questions\n";

/// Everything a write derives rows from, spelled the awkward ways: tags in
/// mixed case and twice, numbers `jsonb` prints another way, nested values,
/// dates, observations with a context, the same observation, relation and link
/// twice, aliases, heading fragments, other domains and a non-ASCII text.
const RICH: &str = "---\ntype: guide\ntitle: \"Rich: \u{dc}bersicht\"\npermalink: rich\ntags: [Pump, pump, Nacht, \u{c4}rger]\nstatus: current\nrecorded_at: 2026-01-01\nvalid_from: 2026-01-02\nvalid_to: 2027-01-02\ndescription: What the pump does\nsources: [a, b, a]\nscore: 1.50\nhuge: 1e16\nsmall: 1.0e-7\nlong: 0.1234567890123456789\nbig: 12345678901234567890\nwhole: 3.0\nnothing: null\nflag: true\nnested:\n  deep: [1, 2.0, {x: y}]\n  empty: {}\n---\n\n# Rich\n\nIt starts with [[other]], again [[other]], [[Other|the other]] and [[b#Setup]].\n\n- [fact] the pump purges #Night #night (since May)\n- [fact] the pump purges #Night #night (since May)\n- [idea] a second line,\n  which wraps #purge\n- relates_to [[other]]\n- relates_to [[other]]\n- depends_on [[elsewhere:Some Page#Part|a page]]\n- [[Log: Weekly Notes]]\n\n## Part\n\n```\n- [fact] not one, it is code\n```\n\nMore text with `code` and [[C# Basics]].\n";

const BARE: &str = "# Bare\n\nNo frontmatter, and a [link](other.md) to follow.\n";

const PAGE: &str = "---\ntitle: P\n---\n\n# P\n\nThe top.\n\n## Part\n<!-- r:aaaa1111 -->\n\nText with ```inline``` code.\n\n## Next\n\nMore.\n";

/// A corpus of the shapes above, one file with Windows line ends, synced into
/// domain `d` by the current parser.
async fn synced_corpus(store: &dyn Store, root: &Path) -> DomainId {
    std::fs::create_dir_all(root.join("reflections")).unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    for (path, text) in [
        ("MANIFEST.md", MANIFEST),
        ("rich.md", RICH),
        ("bare.md", BARE),
        ("other.md", OTHER),
        ("sub/wrapped.md", WRAPPED),
        ("sub/linker.md", LINKER),
        ("build.md", INLINE_CODE),
        ("reflections/p.md", PAGE),
    ] {
        std::fs::write(root.join(path), text).unwrap();
    }
    std::fs::write(root.join("b.md"), BEE.replace('\n', "\r\n")).unwrap();
    let report = sync_domain_with(store, "d", root, &params()).await.unwrap();
    assert_eq!(report.added, 8, "{report:?}");
    assert_eq!(report.failed, [], "{report:?}");
    store.domain_id("d").await.unwrap().unwrap()
}

/// Give every chunk of `domain` a vector of `fake` and answer the chunk rows:
/// each table's `(chunk id, text)`.
async fn embed_all(store: &dyn Store, domain: DomainId) -> Vec<(i64, String)> {
    for table in [ChunkTable::Engram, ChunkTable::Reflection] {
        let jobs = store
            .chunks_needing_embedding_in(table, "fake", Some(&[domain]), 1000, None)
            .await
            .unwrap();
        let rows: Vec<EmbeddingRow> = jobs
            .iter()
            .map(|job| EmbeddingRow {
                chunk_id: job.chunk_id,
                embedding: vec![0.6, 0.8],
                dims: 2,
            })
            .collect();
        store
            .store_embeddings_in(table, &rows, "fake")
            .await
            .unwrap();
    }
    let rows = chunk_rows(store, domain).await;
    assert!(rows.len() > 8, "{rows:?}");
    rows
}

/// The chunk rows of `domain`, vector or not: asked for a model no chunk has.
async fn chunk_rows(store: &dyn Store, domain: DomainId) -> Vec<(i64, String)> {
    let mut rows = Vec::new();
    for table in [ChunkTable::Engram, ChunkTable::Reflection] {
        let jobs = store
            .chunks_needing_embedding_in(table, "another", Some(&[domain]), 1000, None)
            .await
            .unwrap();
        rows.extend(jobs.into_iter().map(|job| (job.chunk_id, job.text)));
    }
    rows
}

/// How many chunks of `domain` have no vector.
async fn without_vector(store: &dyn Store, domain: DomainId) -> usize {
    let mut n = 0;
    for table in [ChunkTable::Engram, ChunkTable::Reflection] {
        n += store
            .chunks_needing_embedding_in(table, "fake", Some(&[domain]), 1000, None)
            .await
            .unwrap()
            .len();
    }
    n
}

/// The comparison has no false difference: a corpus this parser derived is
/// compared whole, nothing is written, every chunk keeps its row and its
/// vector, and the domain is stamped.
async fn a_fresh_file_corpus_compares_equal(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = synced_corpus(&*store, &root).await;
    let chunks = embed_all(&*store, domain).await;
    let stamps = store.file_stamps(domain).await.unwrap();
    store.set_parse_generation(domain, 0).await.unwrap();

    let mut report = SyncReport::default();
    let run = reparse(&*store, "d", domain, Some(&root), &params())
        .run(&mut report)
        .await
        .unwrap();
    assert_eq!(run, done(8, 0), "{report:?}");
    assert!(report.changes.is_empty(), "{report:?}");
    assert!(report.reflection_changes.is_empty(), "{report:?}");
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
    assert_eq!(chunk_rows(&*store, domain).await, chunks);
    assert_eq!(without_vector(&*store, domain).await, 0);
    assert_eq!(store.file_stamps(domain).await.unwrap(), stamps);
}

/// The same for a virtual domain, whose rows hold the whole document.
async fn a_fresh_virtual_corpus_compares_equal(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let domain = store
        .upsert_domain("v", None, DomainKind::Virtual)
        .await
        .unwrap();
    let corpus = [
        ("MANIFEST.md", MANIFEST),
        ("bare.md", BARE),
        ("other.md", OTHER),
        ("rich.md", RICH),
        ("wrapped.md", WRAPPED),
    ];
    for (path, text) in corpus {
        let stamp = FileStamp {
            mtime: 1_700_000_000,
            size: text.len() as u64,
            sha256: sha256(text),
        };
        let mut record = EngramRecord::from_engram(&parse_engram(text).unwrap(), path, stamp);
        record.content = text.to_string();
        store.upsert_engram(domain, &record).await.unwrap();
    }
    store.set_parse_generation(domain, 0).await.unwrap();
    let (run, report) = reparse_virtual(&*store, domain).await;
    assert_eq!(run, done(corpus.len(), 0), "{report:?}");
}

/// Every column a parser derives counts: with any one of them changed in the
/// store, the reparse finds the row and puts it right.
async fn every_derived_column_counts(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = synced_corpus(&*store, &root).await;
    let stamp = store.file_stamps(domain).await.unwrap()["rich.md"].clone();
    let right = EngramRecord::from_engram(&parse_engram(RICH).unwrap(), "rich.md", stamp);
    let read = async || {
        let mut rows = store
            .derived_rows(domain, &["rich.md".to_string()])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    };
    assert!(read().await.agrees_with(&right));

    type Break = (&'static str, fn(&mut EngramRecord));
    let breaks: [Break; 23] = [
        ("permalink", |r| r.permalink = "richer".into()),
        ("title", |r| r.title = "Poor".into()),
        ("type", |r| r.engram_type = "engram".into()),
        ("status", |r| r.status = "draft".into()),
        ("recorded_at", |r| r.recorded_at = None),
        ("valid_from", |r| r.valid_from = None),
        ("valid_to", |r| r.valid_to = Some("2028-01-01".into())),
        ("timestamp", |r| r.timestamp = Some("2026-01-01".into())),
        ("description", |r| r.description = None),
        ("content", |r| r.content.push('x')),
        ("metadata", |r| r.metadata["score"] = 1.25.into()),
        ("tags", |r| r.tags.retain(|t| t != "Nacht")),
        ("observation line", |r| r.observations[0].line += 1),
        ("observation category", |r| {
            r.observations[0].category = "idea".into()
        }),
        ("observation content", |r| {
            r.observations[0].content.push('x')
        }),
        ("observation tags", |r| r.observations[0].tags.clear()),
        ("observation context", |r| r.observations[0].context = None),
        ("observation count", |r| {
            r.observations.remove(1);
        }),
        ("relation", |r| r.relations[0].rel_type = "part_of".into()),
        ("relation alias", |r| {
            for relation in &mut r.relations {
                relation.to_alias = None;
            }
        }),
        ("relation count", |r| {
            r.relations.remove(0);
        }),
        ("link", |r| r.links[0].to_target = "else".into()),
        ("link whole", |r| {
            for link in &mut r.links {
                link.to_whole = None;
            }
        }),
    ];
    for (what, change) in breaks {
        let mut broken = right.clone();
        change(&mut broken);
        assert_ne!(broken, right, "{what}: the fixture has it");
        store.upsert_engram(domain, &broken).await.unwrap();
        store.set_parse_generation(domain, 0).await.unwrap();
        assert!(!read().await.agrees_with(&right), "{what} is compared");
        let mut report = SyncReport::default();
        let run = reparse(&*store, "d", domain, Some(&root), &params())
            .run(&mut report)
            .await
            .unwrap();
        assert_eq!(run, done(8, 1), "{what}: {report:?}");
        assert!(read().await.agrees_with(&right), "{what} is right again");
    }
}

/// A rewritten engram whose text gives the same chunks keeps them, vectors
/// and row ids included: the staged fragments differ in their observation and
/// relation rows alone.
async fn a_rewrite_keeps_unchanged_chunks(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = synced_corpus(&*store, &root).await;
    let chunks = embed_all(&*store, domain).await;
    let stamp = store.file_stamps(domain).await.unwrap()["sub/wrapped.md"].clone();
    store
        .upsert_engram(domain, &fragment_record(WRAPPED, "sub/wrapped.md", stamp))
        .await
        .unwrap();
    store.set_parse_generation(domain, 0).await.unwrap();

    let report = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(report.updated, 1, "{report:?}");
    assert_eq!(chunk_rows(&*store, domain).await, chunks);
    assert_eq!(without_vector(&*store, domain).await, 0);
}

/// Writing the chunks an engram holds changes no row, and other chunks replace
/// them. A chunk that lost its vector while another of the same text has one
/// takes it over, which is what `reindex --full` repairs.
async fn the_same_chunks_are_not_written_again(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let domain = staged_virtual_domain(&*store).await;
    let id = store.lookup_id("v", "wrapped").await.unwrap().unwrap();
    let chunk = |seq: i64, text: &str| NewChunk {
        seq,
        text: text.to_string(),
        text_hash: sha256(text),
    };
    let set = [chunk(0, "one"), chunk(1, "two"), chunk(2, "one")];
    store.replace_chunks(id, &set).await.unwrap();
    let before = embed_all_of(&*store, domain, 3).await;

    store.replace_chunks(id, &set).await.unwrap();
    assert_eq!(chunk_rows(&*store, domain).await, before);
    assert_eq!(without_vector(&*store, domain).await, 0);

    // The first chunk alone keeps its vector: the third takes it over.
    store.replace_chunks(id, &[chunk(0, "one")]).await.unwrap();
    store
        .replace_chunks(id, &[chunk(0, "one"), chunk(1, "two")])
        .await
        .unwrap();
    assert_eq!(without_vector(&*store, domain).await, 1, "two is new");
    let rows = chunk_rows(&*store, domain).await;
    store
        .replace_chunks(id, &[chunk(0, "one"), chunk(1, "two")])
        .await
        .unwrap();
    assert_eq!(chunk_rows(&*store, domain).await, rows);
}

/// [`embed_all`] for a domain of exactly `n` chunks.
async fn embed_all_of(store: &dyn Store, domain: DomainId, n: usize) -> Vec<(i64, String)> {
    let jobs = store
        .chunks_needing_embedding("fake", Some(&[domain]), 1000, None)
        .await
        .unwrap();
    let rows: Vec<EmbeddingRow> = jobs
        .iter()
        .map(|job| EmbeddingRow {
            chunk_id: job.chunk_id,
            embedding: vec![0.6, 0.8],
            dims: 2,
        })
        .collect();
    store.store_embeddings(&rows, "fake").await.unwrap();
    let rows = chunk_rows(store, domain).await;
    assert_eq!(rows.len(), n, "{rows:?}");
    rows
}

/// A Reflection page an older parser cut into other sections, or titled
/// otherwise, is cut again from its stored text; the engrams are not written.
async fn a_reflection_page_is_cut_again(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = synced_corpus(&*store, &root).await;
    embed_all(&*store, domain).await;
    let right = store.reflection_chunks(domain, "p.md").await.unwrap();
    assert!(right.len() > 1, "{right:?}");
    // The older parser read no heading below the inline code.
    store
        .replace_reflection_chunks(domain, "p.md", &right[..right.len() - 1])
        .await
        .unwrap();
    let mut row = store.get_reflection(domain, "p.md").await.unwrap().unwrap();
    row.title = "An older title".to_string();
    store.upsert_reflection(domain, &row).await.unwrap();
    store.set_parse_generation(domain, 0).await.unwrap();

    let report = sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(report.updated, 0, "{report:?}");
    assert_eq!(report.reflection_changes.len(), 1, "{report:?}");
    assert_eq!(
        store.reflection_chunks(domain, "p.md").await.unwrap(),
        right
    );
    let row = store.get_reflection(domain, "p.md").await.unwrap().unwrap();
    assert_eq!(row.title, "P");
    assert_eq!(
        without_vector(&*store, domain).await,
        1,
        "only the section that came back needs a vector"
    );
}

parity!(
    fresh_file_corpus_compares_equal,
    a_fresh_file_corpus_compares_equal
);
parity!(
    fresh_virtual_corpus_compares_equal,
    a_fresh_virtual_corpus_compares_equal
);
parity!(
    every_derived_column_is_compared,
    every_derived_column_counts
);
parity!(
    rewrite_keeps_unchanged_chunks,
    a_rewrite_keeps_unchanged_chunks
);
parity!(
    same_chunks_are_not_written_again,
    the_same_chunks_are_not_written_again
);
parity!(reflection_page_is_cut_again, a_reflection_page_is_cut_again);

// --- other writers and interruptions -------------------------------------------------

/// Three wrapped engrams of a file domain, all staged as fragments.
async fn three_staged(store: &dyn Store, root: &Path) -> DomainId {
    three_staged_as(store, "d", root).await
}

async fn three_staged_as(store: &dyn Store, domain_name: &str, root: &Path) -> DomainId {
    std::fs::create_dir_all(root).unwrap();
    // Not the path's own slug, which a rename would carry along.
    let text = |name: &str| WRAPPED.replace("permalink: wrapped", &format!("permalink: is-{name}"));
    for name in ["a", "b", "c"] {
        std::fs::write(root.join(format!("{name}.md")), text(name)).unwrap();
    }
    sync_domain_with(store, domain_name, root, &params())
        .await
        .unwrap();
    let domain = store.domain_id(domain_name).await.unwrap().unwrap();
    let stamps = store.file_stamps(domain).await.unwrap();
    for name in ["a", "b", "c"] {
        let path = format!("{name}.md");
        let record = fragment_record(&text(name), &path, stamps[&path].clone());
        store.upsert_engram(domain, &record).await.unwrap();
    }
    store.set_parse_generation(domain, 0).await.unwrap();
    assert_eq!(wrapped_counts(store, domain_name).await.0, 0);
    domain
}

/// The reparse of a file domain that takes the lock per batch, one engram a
/// batch.
async fn locked<'a>(
    lock: &'a StoreLock<dyn Store>,
    domain: DomainId,
    root: &'a Path,
    chunk_params: &'a ChunkParams,
) -> Reparse<'a, dyn Store> {
    Reparse {
        store: ReparseStore::locked(lock).await,
        name: "d",
        domain,
        root: Some(root),
        chunk_params,
        walker: None,
    }
}

/// An edit lands while the reparse runs, between two batches and inside one:
/// it gets the store lock at once, and what it wrote stays.
async fn an_edit_lands_while_the_reparse_runs(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = three_staged(&*store.lock().await, &root).await;
    let edit = async |path: &str| {
        let text = std::fs::read_to_string(root.join(path)).unwrap() + "- [fact] edited #purge\n";
        std::fs::write(root.join(path), &text).unwrap();
        let stamp = FileStamp {
            mtime: 1_700_000_100,
            size: text.len() as u64,
            sha256: sha256(&text),
        };
        let record = EngramRecord::from_engram(&parse_engram(&text).unwrap(), path, stamp);
        let store = tokio::time::timeout(std::time::Duration::from_secs(5), store.lock())
            .await
            .expect("the reparse holds no lock here");
        store.upsert_engram(domain, &record).await.unwrap();
    };
    let edit = &edit;
    let seam = |step: ReparseStep| -> ReparseSeam<'_> {
        Box::pin(async move {
            match step {
                // Between the first batch and the second, on the second's row.
                ReparseStep::Done(0) => edit("b.md").await,
                // After the third batch read its row, before it writes.
                ReparseStep::Read(2) => edit("c.md").await,
                _ => {}
            }
        })
    };
    let mut report = SyncReport::default();
    let run = locked(&store, domain, &root, &params())
        .await
        .run_with(&mut report, 1, &seam)
        .await
        .unwrap();
    assert_eq!(run, done(3, 1), "{report:?}");
    let store = store.lock().await;
    assert_eq!(
        wrapped_counts(&*store, "d").await.0,
        5,
        "one of a, two each of the edited b and c"
    );
    for path in ["b.md", "c.md"] {
        assert_eq!(
            store.file_stamps(domain).await.unwrap()[path].sha256,
            sha256(&std::fs::read_to_string(root.join(path)).unwrap())
        );
    }
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
}

/// A run dropped half way keeps the batches it committed and the old
/// generation; the next one writes only the rest, then stamps.
async fn a_run_dropped_half_way_goes_on(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = three_staged(&*store.lock().await, &root).await;
    let reached = tokio::sync::Notify::new();
    let reached = &reached;
    let seam = |step: ReparseStep| -> ReparseSeam<'_> {
        Box::pin(async move {
            if step == ReparseStep::Read(1) {
                reached.notify_one();
                std::future::pending::<()>().await;
            }
        })
    };
    let mut report = SyncReport::default();
    {
        let params = params();
        let run = locked(&store, domain, &root, &params).await;
        tokio::select! {
            _ = run.run_with(&mut report, 1, &seam) => panic!("it waits at the seam"),
            () = reached.notified() => {}
        }
    }
    assert_eq!(report.updated, 1, "the first batch is in the report");
    {
        let store = store.lock().await;
        assert_eq!(wrapped_counts(&*store, "d").await.0, 1);
        assert_eq!(generation(&*store, domain).await, 0);
    }

    let mut report = SyncReport::default();
    let run = locked(&store, domain, &root, &params())
        .await
        .run(&mut report)
        .await
        .unwrap();
    assert_eq!(run, done(3, 2), "{report:?}");
    let store = store.lock().await;
    assert_eq!(wrapped_counts(&*store, "d").await.0, 3);
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
}

/// A file that is gone, or that changed without its time and size moving: the
/// first keeps its row for the walk to settle, and holds the stamp until then,
/// the second is indexed as it is.
async fn files_that_moved_on_are_settled(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = three_staged(&*store, &root).await;
    std::fs::remove_file(root.join("a.md")).unwrap();
    let changed = std::fs::read_to_string(root.join("b.md"))
        .unwrap()
        .replace("pump rules", "pond rules");
    std::fs::write(root.join("b.md"), &changed).unwrap();

    let mut report = SyncReport::default();
    let run = reparse(&*store, "d", domain, Some(&root), &params())
        .run(&mut report)
        .await
        .unwrap();
    let left = Reparsed {
        stamped: false,
        left_out: vec!["a.md".to_string()],
        ..done(3, 2).unwrap()
    };
    assert_eq!(run, Some(left), "{report:?}");
    let stamps = store.file_stamps(domain).await.unwrap();
    assert!(stamps.contains_key("a.md"), "left to the next walk");
    assert_eq!(stamps["b.md"].sha256, sha256(&changed));
    assert_eq!(report.failed, [], "{report:?}");

    sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert!(
        !store
            .file_stamps(domain)
            .await
            .unwrap()
            .contains_key("a.md")
    );
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
}

/// A virtual engram whose stored text no longer parses, or is missing, keeps
/// the rows of its last good version, and neither holds the domain back.
async fn a_virtual_text_that_gives_nothing_keeps_its_rows(store: Arc<StoreLock<dyn Store>>) {
    let store = store.lock().await;
    let domain = staged_virtual_domain(&*store).await;
    let stamp = store.file_stamps(domain).await.unwrap()["other.md"].clone();
    for (path, content) in [
        ("broken.md", "---\ntitle: [\n---\n\n# X\n"),
        ("gone.md", ""),
    ] {
        let mut record =
            EngramRecord::from_engram(&parse_engram(OTHER).unwrap(), path, stamp.clone());
        record.permalink = path.trim_end_matches(".md").to_string();
        record.content = content.to_string();
        store.upsert_engram(domain, &record).await.unwrap();
    }
    let paths = ["broken.md".to_string(), "gone.md".to_string()];
    let before = store.derived_rows(domain, &paths).await.unwrap();
    assert_eq!(before.len(), 2);

    let (run, report) = reparse_virtual(&*store, domain).await;
    assert_eq!(run, done(4, 1), "{report:?}");
    assert_eq!(report.failed, [], "{report:?}");
    assert_eq!(store.derived_rows(domain, &paths).await.unwrap(), before);
}

parity!(
    edit_lands_while_the_reparse_runs,
    an_edit_lands_while_the_reparse_runs
);
parity!(run_dropped_half_way_goes_on, a_run_dropped_half_way_goes_on);
parity!(
    files_that_moved_on_are_settled_by_the_reparse,
    files_that_moved_on_are_settled
);
parity!(
    virtual_text_that_gives_nothing_keeps_its_rows,
    a_virtual_text_that_gives_nothing_keeps_its_rows
);

/// On a shared database a file domain is its host's: a reparse whose instance
/// does not hold the domain's lock writes no row and no stamp.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_domain_another_instance_hosts_is_left_alone() {
    let Some(scratch) = crate::pg::scratch("rp") else {
        return;
    };
    let store = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = staged_file_domain(&store, &root).await;
    let now = "2026-12-29T12:00:00Z";
    store
        .claim_domain_host(domain, "theirs", "theirs", now, now, false)
        .await
        .unwrap();
    let store: &dyn Store = &store;
    let params = params();
    let as_walker = |walker| Reparse {
        walker: Some(walker),
        ..reparse(store, "d", domain, Some(&root), &params)
    };
    let mut report = SyncReport::default();
    let err = as_walker("ours")
        .run(&mut report)
        .await
        .expect_err("another instance hosts it");
    assert!(
        matches!(err, crystalline_index::IndexError::NotHost(_)),
        "{err}"
    );
    assert!(report.changes.is_empty(), "{report:?}");
    assert_eq!(generation(store, domain).await, 0);
    assert_eq!(wrapped_counts(store, "d").await, (0, 0));

    let run = as_walker("theirs").run(&mut report).await.unwrap();
    assert_eq!(run, done(2, 1), "the host does it");
}

/// What a reindex told its caller, in order: the domain and the paths.
#[derive(Default)]
struct Told(std::sync::Mutex<Vec<(String, Vec<String>)>>);

#[async_trait::async_trait]
impl crystalline_index::ReindexHooks for Told {
    async fn after_apply(&self, name: &str, report: &SyncReport) {
        assert_eq!(report.domain, name);
        let paths = report.changes.iter().map(|c| c.path.clone()).collect();
        self.0.lock().unwrap().push((name.to_string(), paths));
    }
}

/// An incremental reindex walks and applies every domain before it compares
/// the first one, and each domain's report still holds what its reparse did.
async fn a_reindex_walks_every_domain_first(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let mut targets = Vec::new();
    for name in ["one", "two"] {
        let root = tmp.path().join(name);
        let store = store.lock().await;
        let domain = three_staged_as(&*store, name, &root).await;
        assert_eq!(generation(&*store, domain).await, 0);
        std::fs::write(root.join("new.md"), OTHER).unwrap();
        targets.push((name.to_string(), root));
    }
    let told = Told::default();
    let reports = crystalline_index::reindex_domains(&*store, &targets, &params(), None, &told)
        .await
        .unwrap();
    let staged = ["a.md", "b.md", "c.md"].map(str::to_string).to_vec();
    let new = vec!["new.md".to_string()];
    assert_eq!(
        *told.0.lock().unwrap(),
        [
            ("one".to_string(), new.clone()),
            ("two".to_string(), new),
            ("one".to_string(), staged.clone()),
            ("two".to_string(), staged),
        ]
    );
    for report in reports {
        assert_eq!((report.added, report.updated), (1, 3), "{report:?}");
    }
}
parity!(
    reindex_walks_every_domain_first,
    a_reindex_walks_every_domain_first
);

/// A caller that reparses itself, as the daemon does.
#[derive(Default)]
struct ReparsesItself {
    told: Told,
    asked: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl crystalline_index::ReindexHooks for ReparsesItself {
    async fn after_apply(&self, name: &str, report: &SyncReport) {
        self.told.after_apply(name, report).await;
    }

    async fn reparse(&self, name: &str, _domain: DomainId, _root: &Path) -> Option<SyncReport> {
        self.asked.lock().unwrap().push(name.to_string());
        let change = crystalline_index::PathChange {
            kind: crystalline_index::PathChangeKind::Modified,
            path: "a.md".to_string(),
            from: None,
            from_permalink: None,
            permalink: None,
            checksum: None,
        };
        Some(SyncReport {
            domain: name.to_string(),
            updated: 1,
            changes: vec![change],
            ..SyncReport::default()
        })
    }
}

/// A hook that reparses a domain keeps the driver from it: the driver folds
/// its report in and tells nobody about it. A forced run parses every file, so
/// it asks no hook.
async fn a_hook_that_reparses(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("one");
    let domain = three_staged_as(&*store.lock().await, "one", &root).await;
    std::fs::write(root.join("new.md"), OTHER).unwrap();
    let targets = [("one".to_string(), root)];
    let hooks = ReparsesItself::default();
    let reports = crystalline_index::reindex_domains(&*store, &targets, &params(), None, &hooks)
        .await
        .unwrap();
    let new = ("one".to_string(), vec!["new.md".to_string()]);
    assert_eq!(*hooks.told.0.lock().unwrap(), [new], "the walk's alone");
    assert_eq!(*hooks.asked.lock().unwrap(), ["one"]);
    assert_eq!((reports[0].added, reports[0].updated), (1, 1));
    assert!(reports[0].changes.iter().any(|c| c.path == "a.md"));
    assert_eq!(generation(&*store.lock().await, domain).await, 0);

    let full = Some(crystalline_index::RebuildKind::Full);
    crystalline_index::reindex_domains(&*store, &targets, &params(), full, &hooks)
        .await
        .unwrap();
    assert_eq!(hooks.asked.lock().unwrap().len(), 1);
}
parity!(
    a_hook_that_reparses_keeps_the_driver_from_reparsing,
    a_hook_that_reparses
);

// --- engrams that move while the reparse runs ------------------------------------------

/// Move files and their rows as a rename on disk and the walk that settles it
/// do: every file and every row first goes to a name of its own, so a swap is
/// a list of moves as well.
async fn rename_all(store: &dyn Store, domain: DomainId, root: &Path, moves: &[(&str, &str)]) {
    rename_on_disk(root, moves);
    rename_rows(store, domain, moves).await;
}

fn rename_on_disk(root: &Path, moves: &[(&str, &str)]) {
    for (n, (from, _)) in moves.iter().enumerate() {
        std::fs::rename(root.join(from), root.join(format!("moving-{n}"))).unwrap();
    }
    for (n, (_, to)) in moves.iter().enumerate() {
        std::fs::create_dir_all(root.join(to).parent().unwrap()).unwrap();
        std::fs::rename(root.join(format!("moving-{n}")), root.join(to)).unwrap();
    }
}

async fn rename_rows(store: &dyn Store, domain: DomainId, moves: &[(&str, &str)]) {
    let tx = store.begin().await.unwrap();
    for (n, (from, _)) in moves.iter().enumerate() {
        store
            .rename_engram(domain, from, &format!("moving-{n}"))
            .await
            .unwrap();
    }
    for (n, (_, to)) in moves.iter().enumerate() {
        store
            .rename_engram(domain, &format!("moving-{n}"), to)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

/// What moves, and in which window of a run of one engram a batch.
struct MoveCase {
    what: &'static str,
    at: ReparseStep,
    moves: &'static [(&'static str, &'static str)],
    /// Where the three engrams are afterwards.
    paths: [&'static str; 3],
}

const MOVE_CASES: &[MoveCase] = &[
    MoveCase {
        what: "to a later path",
        at: ReparseStep::Done(0),
        moves: &[("b.md", "z.md")],
        paths: ["a.md", "c.md", "z.md"],
    },
    MoveCase {
        what: "to an earlier path",
        at: ReparseStep::Done(0),
        moves: &[("c.md", "0.md")],
        paths: ["0.md", "a.md", "b.md"],
    },
    MoveCase {
        what: "a swap of one compared and one not",
        at: ReparseStep::Done(0),
        moves: &[("a.md", "c.md"), ("c.md", "a.md")],
        paths: ["a.md", "b.md", "c.md"],
    },
    MoveCase {
        what: "onto the path of one compared, which left it",
        at: ReparseStep::Done(0),
        moves: &[("a.md", "z.md"), ("b.md", "a.md")],
        paths: ["a.md", "c.md", "z.md"],
    },
    MoveCase {
        what: "a folder",
        at: ReparseStep::Listed,
        moves: &[
            ("a.md", "new/a.md"),
            ("b.md", "new/b.md"),
            ("c.md", "new/c.md"),
        ],
        paths: ["new/a.md", "new/b.md", "new/c.md"],
    },
    MoveCase {
        what: "between read and write",
        at: ReparseStep::Read(1),
        moves: &[("b.md", "z.md")],
        paths: ["a.md", "c.md", "z.md"],
    },
    MoveCase {
        what: "a swap between read and write",
        at: ReparseStep::Read(1),
        moves: &[("a.md", "b.md"), ("b.md", "a.md")],
        paths: ["a.md", "b.md", "c.md"],
    },
    MoveCase {
        what: "in the last batch",
        at: ReparseStep::Read(2),
        moves: &[("c.md", "0.md")],
        paths: ["0.md", "a.md", "b.md"],
    },
];

/// Whatever moves in whatever window: every engram has this parser's rows at
/// the end, wherever it is then, and only then is the domain stamped.
async fn an_engram_that_moves_is_reparsed(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    for (n, case) in MOVE_CASES.iter().enumerate() {
        let what = case.what;
        let name = format!("d{n}");
        let root = tmp.path().join(&name);
        let domain = three_staged_as(&*store.lock().await, &name, &root).await;
        let (lock, folder) = (&store, &root);
        let seam = |step: ReparseStep| -> ReparseSeam<'_> {
            Box::pin(async move {
                if step == case.at {
                    rename_all(&*lock.lock().await, domain, folder, case.moves).await;
                }
            })
        };
        let mut report = SyncReport::default();
        let run = locked(&store, domain, &root, &params())
            .await
            .run_with(&mut report, 1, &seam)
            .await
            .unwrap();
        assert_eq!(run, done(3, 3), "{what}: {report:?}");
        let store = store.lock().await;
        assert_eq!(wrapped_counts(&*store, &name).await.0, 3, "{what}");
        let stamps = store.file_stamps(domain).await.unwrap();
        let mut held: Vec<&str> = stamps.keys().map(String::as_str).collect();
        held.sort_unstable();
        assert_eq!(held, case.paths, "{what}");
        assert_eq!(
            generation(&*store, domain).await,
            PARSE_GENERATION,
            "{what}"
        );
    }
}

/// A file renamed on disk whose row has not followed yet: there is no text at
/// the row's path, and the walk that moves the row later parses nothing. So
/// the domain is not stamped, and the sync that settles the rename compares.
async fn a_rename_the_index_has_not_seen_holds_the_stamp(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    let domain = three_staged(&*store.lock().await, &root).await;
    rename_on_disk(&root, &[("c.md", "z.md")]);
    let mut report = SyncReport::default();
    let run = locked(&store, domain, &root, &params())
        .await
        .run(&mut report)
        .await
        .unwrap()
        .unwrap();
    assert!(!run.stamped, "{report:?}");
    assert_eq!((run.checked, run.rewritten), (3, 2));
    assert_eq!(report.failed, [], "nothing is wrong with it: {report:?}");
    let store = store.lock().await;
    assert_eq!(generation(&*store, domain).await, 0);

    sync_domain_with(&*store, "d", &root, &params())
        .await
        .unwrap();
    assert_eq!(wrapped_counts(&*store, "d").await.0, 3);
    assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
}

/// The move of a virtual engram gives its row a new path and parses nothing.
async fn a_virtual_engram_that_moves_is_reparsed(store: Arc<StoreLock<dyn Store>>) {
    // `other.md` is batch 0 and `wrapped.md` batch 1.
    for (at, to) in [
        (ReparseStep::Listed, "zoo/moved.md"),
        (ReparseStep::Done(0), "a/moved.md"),
        (ReparseStep::Read(1), "zoo/moved.md"),
    ] {
        let domain = {
            let store = store.lock().await;
            if let Some(v) = store.domain_id("v").await.unwrap() {
                store.clear_domain(v).await.unwrap();
                store
                    .set_parse_generation(v, PARSE_GENERATION)
                    .await
                    .unwrap();
            }
            staged_virtual_domain(&*store).await
        };
        let lock = &store;
        let seam = |step: ReparseStep| -> ReparseSeam<'_> {
            Box::pin(async move {
                if step == at {
                    lock.lock()
                        .await
                        .readdress_engram(domain, "wrapped.md", to, "wrapped")
                        .await
                        .unwrap();
                }
            })
        };
        let mut report = SyncReport::default();
        let chunk_params = params();
        let run = Reparse {
            store: ReparseStore::locked(&store).await,
            name: "v",
            domain,
            root: None,
            chunk_params: &chunk_params,
            walker: None,
        }
        .run_with(&mut report, 1, &seam)
        .await
        .unwrap();
        assert_eq!(run, done(2, 1), "{at:?}: {report:?}");
        let store = store.lock().await;
        assert_eq!(wrapped_counts(&*store, "v").await, (1, 1), "{at:?}");
        let found = store.find_engram("v", "wrapped").await.unwrap().unwrap();
        assert_eq!(found.path, to);
        assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
    }
}

parity!(
    engram_that_moves_is_reparsed,
    an_engram_that_moves_is_reparsed
);
parity!(
    rename_the_index_has_not_seen_holds_the_stamp,
    a_rename_the_index_has_not_seen_holds_the_stamp
);
parity!(
    virtual_engram_that_moves_is_reparsed,
    a_virtual_engram_that_moves_is_reparsed
);

/// Two instances on one Postgres schema: B moves a virtual engram A was about
/// to compare, and moves it again while A writes, the second move not
/// committed yet. A's write waits for it, finds no row at the path it read,
/// and A goes round again before it stamps.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn a_move_not_committed_yet_is_waited_for_on_postgres() {
    use crystalline_index::ReadStore;
    let Some(scratch) = crate::pg::scratch("rp") else {
        return;
    };
    let a = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let b = crystalline_index::PostgresStore::open_in_schema(scratch.url(), scratch.name())
        .await
        .unwrap();
    let domain = staged_virtual_domain(&a).await;
    let moved = tokio::sync::Notify::new();
    let read = tokio::sync::Notify::new();
    let (b, moved, read) = (&b, &moved, &read);
    let seam = |step: ReparseStep| -> ReparseSeam<'_> {
        Box::pin(async move {
            match step {
                ReparseStep::Listed => b_moves(b, domain).await,
                ReparseStep::Done(1) => {
                    read.notify_one();
                    moved.notified().await;
                }
                _ => {}
            }
        })
    };
    let mover = async {
        read.notified().await;
        let tx = b.begin().await.unwrap();
        b.readdress_engram(domain, "away.md", "zoo/moved.md", "wrapped")
            .await
            .unwrap();
        moved.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        tx.commit().await.unwrap();
    };
    let mut report = SyncReport::default();
    let chunk_params = params();
    let reparse = reparse(&a, "v", domain, None, &chunk_params);
    let (run, ()) = tokio::join!(reparse.run_with(&mut report, 1, &seam), mover);
    assert_eq!(run.unwrap(), done(2, 1), "{report:?}");
    assert_eq!(wrapped_counts(&a, "v").await, (1, 1));
    let found = a.find_engram("v", "wrapped").await.unwrap().unwrap();
    assert_eq!(found.path, "zoo/moved.md");
    assert_eq!(generation(&a, domain).await, PARSE_GENERATION);
}

/// B's first move in the test above: the engram leaves the path A listed.
#[cfg(feature = "postgres")]
async fn b_moves(b: &dyn Store, domain: DomainId) {
    b.readdress_engram(domain, "wrapped.md", "away.md", "wrapped")
        .await
        .unwrap();
}

// --- the references of a run -------------------------------------------------------------

/// Where the reference of the engram with `permalink` leads, `None` while it
/// is unresolved.
async fn leads_to(store: &dyn Store, permalink: &str) -> Option<i64> {
    let id = store.lookup_id("d", permalink).await.unwrap().unwrap();
    linked_ids(store, id).await.first().copied()
}

/// The pass over the unresolved references reads all of the domain's, so a run
/// makes it once at its end and in between only after a while. Until then a
/// rewritten engram waits for its references; one that points to it does not.
/// A run that stops before leaves the pass to the next, which makes it with
/// nothing left to rewrite.
async fn references_are_bound_at_the_end(store: Arc<StoreLock<dyn Store>>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("d");
    std::fs::create_dir_all(&root).unwrap();
    let points = BEE
        .replace("title: B\npermalink: b", "title: P\npermalink: points")
        .replace("The steps.", "See [[is-a]].");
    std::fs::write(root.join("points.md"), points).unwrap();
    std::fs::write(root.join("other.md"), OTHER).unwrap();
    // `a.md`, `b.md`, `c.md`, `other.md`, `points.md`: one batch each.
    let domain = three_staged(&*store.lock().await, &root).await;
    let restage = async || {
        let store = store.lock().await;
        let stamps = store.file_stamps(domain).await.unwrap();
        for name in ["a", "b", "c"] {
            let path = format!("{name}.md");
            let text = std::fs::read_to_string(root.join(&path)).unwrap();
            let record = fragment_record(&text, &path, stamps[&path].clone());
            store.upsert_engram(domain, &record).await.unwrap();
        }
        store.set_parse_generation(domain, 0).await.unwrap();
    };
    let seconds = std::time::Duration::from_secs;
    for (bind_every, bound_early) in [(seconds(3600), false), (seconds(0), true)] {
        restage().await;
        let lock = &store;
        let seam = |step: ReparseStep| -> ReparseSeam<'_> {
            Box::pin(async move {
                if step == ReparseStep::Read(1) {
                    let store = lock.lock().await;
                    assert_eq!(wrapped_counts(&*store, "d").await.0, 1, "a is rewritten");
                    let a = leads_to(&*store, "is-a").await;
                    assert_eq!(a.is_some(), bound_early, "{bind_every:?}");
                    assert!(leads_to(&*store, "points").await.is_some());
                }
            })
        };
        let mut report = SyncReport::default();
        let pace = Pace {
            batch: 1,
            bind_every,
        };
        locked(&store, domain, &root, &params())
            .await
            .run_with(&mut report, pace, &seam)
            .await
            .unwrap();
        assert_eq!(report.relations_resolved, 3, "{report:?}");
        let store = store.lock().await;
        for name in ["is-a", "is-b", "is-c", "points"] {
            assert!(leads_to(&*store, name).await.is_some(), "{name}");
        }
        assert_eq!(generation(&*store, domain).await, PARSE_GENERATION);
    }

    // Stopped after the last rewrite, before the pass.
    restage().await;
    let reached = tokio::sync::Notify::new();
    let reached = &reached;
    let seam = |step: ReparseStep| -> ReparseSeam<'_> {
        Box::pin(async move {
            if step == ReparseStep::Done(2) {
                reached.notify_one();
                std::future::pending::<()>().await;
            }
        })
    };
    {
        let params = params();
        let mut report = SyncReport::default();
        let run = locked(&store, domain, &root, &params).await;
        tokio::select! {
            _ = run.run_with(&mut report, 1, &seam) => panic!("it waits at the seam"),
            () = reached.notified() => {}
        }
    }
    assert_eq!(leads_to(&*store.lock().await, "is-a").await, None);
    let run = locked(&store, domain, &root, &params())
        .await
        .run(&mut SyncReport::default())
        .await
        .unwrap();
    assert_eq!(run, done(5, 0));
    let store = store.lock().await;
    for name in ["is-a", "is-b", "is-c", "points"] {
        assert!(leads_to(&*store, name).await.is_some(), "{name}");
    }
}

parity!(
    references_are_bound_at_the_end_of_a_run,
    references_are_bound_at_the_end
);

//! The engine keeps one name table over every registered domain and pushes its
//! spellings into the index, so a domain answers to its MANIFEST `domain_name`
//! as well as to its local name: in the tool parameters (through
//! `Engine::local_domain_name`) and in the references content carries (through
//! the index's `domain_spelling` table).
//!
//! The table follows the MANIFEST: a sync, an edit of a file domain's MANIFEST
//! and an edit of a virtual domain's MANIFEST engram each rebuild it and push
//! what changed. The push compares before it writes, so an unchanged table
//! costs no write and two instances sharing one index do not take a contested
//! spelling from each other on every refresh.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crystalline_core::config::{
    DomainEntry, GlobalConfig, NameOrigin, RenameAnswer, RenameQuestion,
};
use crystalline_index::{Store, StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::Scope;
use crystalline_service::params::{
    BrowseParams, EditParams, ListDomainsParams, ReadParams, SearchParams, WriteParams,
};
use serde_json::Value;

const TODAY: &str = "2026-01-01";

fn engram(title: &str, permalink: &str, body: &str) -> String {
    format!(
        "---\ntype: engram\ntitle: {title}\npermalink: {permalink}\ntags:\n  - t\nstatus: current\nrecorded_at: {TODAY}\n---\n\n# {title}\n\n{body}\n"
    )
}

/// A file domain folder under `dir` holding a MANIFEST that declares
/// `domain_name` (the template writes it) and the given engrams.
fn file_domain(
    dir: &Path,
    folder: &str,
    declared: &str,
    engrams: &[(&str, String)],
) -> DomainEntry {
    let root = dir.join(folder);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("MANIFEST.md"),
        crystalline_core::manifest_template(declared, TODAY),
    )
    .unwrap();
    for (file, text) in engrams {
        std::fs::write(root.join(file), text).unwrap();
    }
    DomainEntry::file(root)
}

type SharedStore = Arc<StoreLock<dyn Store>>;

async fn memory_store() -> SharedStore {
    Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()))
}

/// An engine over `domains`, reading its configuration file from `dir` (which
/// holds none), so no test ever reads the developer's real configuration.
fn engine(store: SharedStore, dir: &Path, domains: Vec<(&str, DomainEntry)>) -> Engine {
    let mut cfg = GlobalConfig::default();
    for (name, entry) in domains {
        cfg.domains.insert(name.to_string(), entry);
    }
    Engine::new(store, cfg, None, Some(dir.join("config.yaml"))).with_state_dir(dir.join("state"))
}

async fn read(engine: &Engine, domain: &str, identifier: &str) -> Value {
    engine
        .read_engram(
            &ReadParams {
                identifier: identifier.to_string(),
                domain: Some(domain.to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap()
}

/// Whether the one prose wikilink of an engram resolved, as the read
/// receipt reports it.
async fn link_resolved(engine: &Engine, domain: &str, identifier: &str) -> bool {
    let read = read(engine, domain, identifier).await;
    let links = read["links"].as_array().expect("a links array");
    assert_eq!(links.len(), 1, "one link in {identifier}: {links:?}");
    links[0]["resolved"].as_bool().unwrap()
}

fn replace_manifest_name(domain: &str, from: &str, to: &str) -> EditParams {
    EditParams {
        identifier: "manifest".to_string(),
        domain: domain.to_string(),
        operation: "find_replace".to_string(),
        find_text: Some(format!("domain_name: {from}")),
        content: Some(format!("domain_name: {to}")),
        expected_replacements: Some(1),
        ..EditParams::default()
    }
}

/// `eng-knowledge` declares `domain_name: eng`; after one sync the name
/// resolves to it and a link spelled with it binds.
#[tokio::test]
async fn a_manifest_domain_name_resolves_after_sync() {
    let tmp = tempfile::tempdir().unwrap();
    let eng = file_domain(
        tmp.path(),
        "eng-knowledge",
        "eng",
        &[("runbook.md", engram("Runbook", "runbook", "the steps"))],
    );
    let ops = file_domain(
        tmp.path(),
        "ops",
        "ops",
        &[(
            "oncall.md",
            engram("Oncall", "oncall", "Follow [[eng:runbook]] first."),
        )],
    );
    let engine = engine(
        memory_store().await,
        tmp.path(),
        vec![("eng-knowledge", eng), ("ops", ops)],
    );

    engine.sync(None).await.unwrap();

    assert_eq!(
        engine.local_domain_name("eng").await.as_deref(),
        Some("eng-knowledge")
    );
    assert_eq!(
        engine.local_domain_name("eng-knowledge").await.as_deref(),
        Some("eng-knowledge")
    );
    assert_eq!(engine.local_domain_name("nowhere").await, None);
    assert_eq!(
        engine.localize_visible("eng", &HashSet::new()).await,
        "eng-knowledge"
    );
    assert_eq!(
        engine.localize_visible("nowhere", &HashSet::new()).await,
        "nowhere"
    );
    assert!(
        link_resolved(&engine, "ops", "oncall").await,
        "a link spelled with the canonical name binds"
    );
}

/// Editing the MANIFEST to `domain_name: platform` moves the name: the old
/// one resolves nowhere, a link spelled with it unbinds, and a link written
/// with the new one binds.
#[tokio::test]
async fn a_manifest_edit_changes_the_table() {
    let tmp = tempfile::tempdir().unwrap();
    let eng = file_domain(
        tmp.path(),
        "eng-knowledge",
        "eng",
        &[("runbook.md", engram("Runbook", "runbook", "the steps"))],
    );
    let ops = file_domain(
        tmp.path(),
        "ops",
        "ops",
        &[(
            "oncall.md",
            engram("Oncall", "oncall", "Follow [[eng:runbook]] first."),
        )],
    );
    let engine = engine(
        memory_store().await,
        tmp.path(),
        vec![("eng-knowledge", eng), ("ops", ops)],
    );
    engine.sync(None).await.unwrap();
    assert!(link_resolved(&engine, "ops", "oncall").await);

    engine
        .edit_engram(&replace_manifest_name("eng-knowledge", "eng", "platform"))
        .await
        .unwrap();

    assert_eq!(
        engine.local_domain_name("platform").await.as_deref(),
        Some("eng-knowledge")
    );
    assert_eq!(engine.local_domain_name("eng").await, None);
    assert!(
        !link_resolved(&engine, "ops", "oncall").await,
        "a link spelled with the former canonical name no longer binds"
    );

    engine
        .write_engram(&WriteParams {
            path: None,
            base64: None,
            domain: "ops".to_string(),
            title: "Escalation".to_string(),
            content: Some("Then [[platform:runbook]].".to_string()),
            folder: None,
            engram_type: None,
            tags: Vec::new(),
            status: None,
            metadata: None,
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    assert!(
        link_resolved(&engine, "ops", "escalation").await,
        "a link spelled with the new canonical name binds"
    );
}

/// A virtual domain's MANIFEST engram declares its name the same way.
#[tokio::test]
async fn a_virtual_domain_declares_its_name_too() {
    let tmp = tempfile::tempdir().unwrap();
    let store = memory_store().await;
    let engine = engine(
        store.clone(),
        tmp.path(),
        vec![("scratch", DomainEntry::virtual_domain())],
    );
    engine.domain_add_virtual("scratch").await.unwrap();
    assert_eq!(engine.local_domain_name("notes").await, None);

    engine
        .edit_engram(&replace_manifest_name("scratch", "scratch", "notes"))
        .await
        .unwrap();

    assert_eq!(
        engine.local_domain_name("notes").await.as_deref(),
        Some("scratch")
    );
    let id = store
        .lock()
        .await
        .domain_id("scratch")
        .await
        .unwrap()
        .expect("the virtual domain has a row");
    let spellings = store.lock().await.domain_spellings().await.unwrap();
    assert!(
        spellings.contains(&("notes".to_string(), id)),
        "the index resolves the declared name too: {spellings:?}"
    );
}

/// A refresh whose table matches what the index already holds writes
/// nothing: the comparison runs before the replace, not inside it.
#[tokio::test]
async fn an_unchanged_table_pushes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let eng = file_domain(tmp.path(), "eng-knowledge", "eng", &[]);
    let engine = engine(
        memory_store().await,
        tmp.path(),
        vec![("eng-knowledge", eng)],
    );
    engine.sync(None).await.unwrap();
    let after_sync = engine.spelling_replaces_issued();
    assert_eq!(after_sync, 1, "the first push records the canonical name");

    engine.refresh_names().await;
    engine.sync(None).await.unwrap();
    engine.refresh_names().await;
    assert_eq!(engine.spelling_replaces_issued(), after_sync);
}

/// Two instances over one index, each registering its own domain that
/// declares the same canonical name. The first to push holds it; neither
/// takes it from the other on later refreshes.
#[tokio::test]
async fn instances_sharing_an_index_do_not_flip_a_contested_name() {
    let tmp = tempfile::tempdir().unwrap();
    let store = memory_store().await;
    let a_dir = tmp.path().join("a-home");
    let b_dir = tmp.path().join("b-home");
    let a = engine(
        store.clone(),
        &a_dir,
        vec![("alpha", file_domain(tmp.path(), "alpha", "shared", &[]))],
    );
    let b = engine(
        store.clone(),
        &b_dir,
        vec![("beta", file_domain(tmp.path(), "beta", "shared", &[]))],
    );
    a.sync(None).await.unwrap();
    b.sync(None).await.unwrap();
    let settled = store.lock().await.domain_spellings().await.unwrap();
    let (a_pushes, b_pushes) = (a.spelling_replaces_issued(), b.spelling_replaces_issued());

    for _ in 0..2 {
        a.refresh_names().await;
        b.refresh_names().await;
    }

    assert_eq!(
        store.lock().await.domain_spellings().await.unwrap(),
        settled,
        "the contested spelling stays where it is"
    );
    assert_eq!(a.spelling_replaces_issued(), a_pushes);
    assert_eq!(b.spelling_replaces_issued(), b_pushes);
}

/// A canonical name equal to the own name of a domain row this instance no
/// longer registers can never land, because the replace re-claims every
/// row's own name last. The comparison knows it and does not retry on every
/// refresh.
#[tokio::test]
async fn a_name_held_by_an_unregistered_row_is_not_retried() {
    let tmp = tempfile::tempdir().unwrap();
    let store = memory_store().await;
    let before = engine(
        store.clone(),
        &tmp.path().join("before"),
        vec![("eng", file_domain(tmp.path(), "old-eng", "eng", &[]))],
    );
    before.sync(None).await.unwrap();

    let after = engine(
        store.clone(),
        &tmp.path().join("after"),
        vec![(
            "eng-knowledge",
            file_domain(tmp.path(), "eng-knowledge", "eng", &[]),
        )],
    );
    after.sync(None).await.unwrap();
    let pushes = after.spelling_replaces_issued();
    after.refresh_names().await;
    after.refresh_names().await;
    assert_eq!(after.spelling_replaces_issued(), pushes);
}

/// `eng-knowledge` declaring `domain_name: eng` with the machine-local alias
/// `old-eng`, beside `ops`, over one store, synced.
async fn eng_with_alias(dir: &Path) -> Engine {
    let mut eng = file_domain(
        dir,
        "eng-knowledge",
        "eng",
        &[(
            "runbook.md",
            engram("Runbook", "runbook", "the rollback steps"),
        )],
    );
    eng.aliases = vec!["old-eng".to_string()];
    let ops = file_domain(dir, "ops", "ops", &[]);
    let engine = engine(
        memory_store().await,
        dir,
        vec![("eng-knowledge", eng), ("ops", ops)],
    );
    engine.sync(None).await.unwrap();
    engine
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
        tags: Vec::new(),
        status: None,
        metadata: None,
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    }
}

/// Every verb takes the canonical name or an alias wherever it takes a
/// domain, and works on the local name behind it.
#[tokio::test]
async fn every_verb_accepts_a_canonical_name_or_an_alias() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = eng_with_alias(tmp.path()).await;

    for (identifier, domain) in [
        ("crystalline://eng/runbook", None),
        ("crystalline://old-eng/runbook", None),
        ("runbook", Some("old-eng")),
        ("runbook", Some("eng")),
    ] {
        let read = engine
            .read_engram(
                &ReadParams {
                    identifier: identifier.to_string(),
                    domain: domain.map(str::to_string),
                    share_link: None,
                    include_images: None,
                },
                &Scope::Unrestricted,
            )
            .await
            .unwrap_or_else(|e| panic!("read {identifier} in {domain:?}: {e}"));
        assert_eq!(read["domain"], "eng-knowledge", "{identifier} {domain:?}");
    }

    let hits = |value: &Value| value["hits"].as_array().map_or(0, Vec::len);
    let search = |domains: Vec<&str>| SearchParams {
        query: Some("rollback".to_string()),
        domains: domains.into_iter().map(str::to_string).collect(),
        search_type: Some("text".to_string()),
        ..SearchParams::default()
    };
    let found = engine
        .search_engrams(&search(vec!["eng"]), &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(hits(&found) > 0, "the canonical name filters: {found}");
    let nobody = engine
        .search_engrams(&search(vec!["nobody"]), &Scope::Unrestricted)
        .await
        .expect("an unmatched filter entry is no error");
    assert_eq!(hits(&nobody), 0, "an unmatched filter matches nothing");

    let written = engine
        .write_engram(&write_params("old-eng", "Canary", "Roll out slowly."))
        .await
        .unwrap();
    assert!(
        tmp.path().join("eng-knowledge/canary.md").is_file(),
        "the write landed in the local domain: {written}"
    );

    let browsed = engine
        .browse_domain(
            &BrowseParams {
                domain: "eng".to_string(),
                path: None,
                depth: None,
                glob: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(browsed["domain"], "eng-knowledge", "{browsed}");
}

/// A spelling that lands on a domain the caller may not see stays exactly as
/// typed, so the ordinary unknown-domain path answers it in the caller's own
/// words.
#[tokio::test]
async fn a_hidden_domain_keeps_the_spelling_the_caller_typed() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = eng_with_alias(tmp.path()).await;
    let hidden: HashSet<String> = ["eng-knowledge".to_string()].into();
    let none = HashSet::new();

    assert_eq!(engine.localize_visible("eng", &none).await, "eng-knowledge");
    assert_eq!(
        engine.localize_visible("old-eng", &none).await,
        "eng-knowledge"
    );
    assert_eq!(engine.localize_visible("eng", &hidden).await, "eng");
    assert_eq!(engine.localize_visible("old-eng", &hidden).await, "old-eng");
    assert_eq!(engine.localize_visible("nobody", &none).await, "nobody");

    let p = ReadParams {
        identifier: "crystalline://old-eng/runbook".to_string(),
        domain: Some("eng".to_string()),
        share_link: None,
        include_images: None,
    };
    let seen = engine.localized(&p, &none).await;
    assert_eq!(seen.identifier, "crystalline://eng-knowledge/runbook");
    assert_eq!(seen.domain.as_deref(), Some("eng-knowledge"));
    let unseen = engine.localized(&p, &hidden).await;
    assert_eq!(unseen.identifier, p.identifier);
    assert_eq!(unseen.domain, p.domain);
}

/// A read judges a link by what its domain spelling means, not by its bytes:
/// the file on disk spelling the target with the alias while the index still
/// holds the row it recorded under the canonical name is the same link.
#[tokio::test]
async fn a_link_respelled_with_an_alias_still_reads_as_resolved() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = eng_with_alias(tmp.path()).await;
    let oncall = tmp.path().join("ops/oncall.md");
    std::fs::write(
        &oncall,
        engram("Oncall", "oncall", "Follow [[eng:runbook]] first."),
    )
    .unwrap();
    engine.sync(Some("ops")).await.unwrap();
    assert!(link_resolved(&engine, "ops", "oncall").await);

    // Same line, same target, another spelling of the same domain; no sync.
    std::fs::write(
        &oncall,
        engram("Oncall", "oncall", "Follow [[old-eng:runbook]] first."),
    )
    .unwrap();
    assert!(
        link_resolved(&engine, "ops", "oncall").await,
        "the alias names the same domain the indexed row points at"
    );
}

/// The watcher hands a root `MANIFEST.md` edit to the targeted sync, and that
/// pass moves the name: the new one resolves and the old one no longer does.
/// Deleting the MANIFEST releases the canonical name.
#[tokio::test]
async fn a_targeted_sync_of_the_manifest_moves_the_name() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = eng_with_alias(tmp.path()).await;
    let manifest = tmp.path().join("eng-knowledge/MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        text.replace("domain_name: eng", "domain_name: platform"),
    )
    .unwrap();

    engine
        .sync_paths("eng-knowledge", vec!["MANIFEST.md".to_string()])
        .await
        .unwrap();
    assert_eq!(
        engine.local_domain_name("platform").await.as_deref(),
        Some("eng-knowledge")
    );
    assert_eq!(engine.local_domain_name("eng").await, None);

    std::fs::remove_file(&manifest).unwrap();
    engine
        .sync_paths("eng-knowledge", vec!["MANIFEST.md".to_string()])
        .await
        .unwrap();
    assert_eq!(engine.local_domain_name("platform").await, None);
    assert_eq!(
        engine.local_domain_name("old-eng").await.as_deref(),
        Some("eng-knowledge"),
        "the alias outlives the MANIFEST"
    );
}

/// A virtual domain registered over a MANIFEST engram that is already in the
/// index (another instance wrote it) answers to the name that engram
/// declares as soon as the registration returns.
#[tokio::test]
async fn registering_a_virtual_domain_over_an_existing_manifest_reads_its_name() {
    let tmp = tempfile::tempdir().unwrap();
    let store = memory_store().await;
    let first = engine(
        store.clone(),
        &tmp.path().join("first"),
        vec![("scratch", DomainEntry::virtual_domain())],
    );
    first.domain_add_virtual("scratch").await.unwrap();
    first
        .edit_engram(&replace_manifest_name("scratch", "scratch", "notes"))
        .await
        .unwrap();

    let second_home = tmp.path().join("second");
    std::fs::create_dir_all(&second_home).unwrap();
    let second = engine(store.clone(), &second_home, vec![]);
    // The second instance has built its table, and read every virtual
    // MANIFEST it registers (none), before the registration.
    second.refresh_names().await;
    assert_eq!(second.local_domain_name("notes").await, None);

    second.domain_add_virtual("scratch").await.unwrap();
    assert_eq!(
        second.local_domain_name("notes").await.as_deref(),
        Some("scratch")
    );
}

/// A freshly opened engine that never refreshed its names (a one-shot
/// command, or a REST request before any MCP connection) still resolves a
/// virtual domain's declared name on its first verb.
#[tokio::test]
async fn a_fresh_engine_resolves_a_virtual_name_on_its_first_verb() {
    let tmp = tempfile::tempdir().unwrap();
    let store = memory_store().await;
    let first = engine(
        store.clone(),
        &tmp.path().join("first"),
        vec![("scratch", DomainEntry::virtual_domain())],
    );
    first.domain_add_virtual("scratch").await.unwrap();
    first
        .edit_engram(&replace_manifest_name("scratch", "scratch", "notes"))
        .await
        .unwrap();

    let fresh = engine(
        store.clone(),
        &tmp.path().join("fresh"),
        vec![("scratch", DomainEntry::virtual_domain())],
    );
    let read = fresh
        .read_engram(
            &ReadParams {
                identifier: "manifest".to_string(),
                domain: Some("notes".to_string()),
                share_link: None,
                include_images: None,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(read["domain"], "scratch");
}

/// Of two table builds racing each other, the one that read its inputs last
/// stands, whichever finishes last: a slower build that started earlier
/// never stores its older table over the newer one.
#[tokio::test]
async fn a_slower_older_build_never_replaces_a_newer_table() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = eng_with_alias(tmp.path()).await;
    let input = |canonical: &str| {
        vec![crystalline_core::NameInput {
            local: "eng-knowledge".to_string(),
            canonical: Some(canonical.to_string()),
            aliases: Vec::new(),
        }]
    };
    let older = engine.names_ticket_for_test();
    let newer = engine.names_ticket_for_test();

    engine.install_names_for_test(newer, &input("platform"));
    let standing = engine.install_names_for_test(older, &input("legacy"));

    assert_eq!(standing.resolve("platform"), Some("eng-knowledge"));
    assert_eq!(standing.resolve("legacy"), None);
    assert_eq!(
        engine.local_domain_name("platform").await.as_deref(),
        Some("eng-knowledge")
    );
}

/// Another process (the CLI's `domain add` beside a running daemon) registers
/// `eng` while `eng-knowledge` declares `domain_name: eng`. Nothing marks this
/// engine's table stale, yet the new local name must win at once: a call
/// naming `eng` reaches the new domain, never the one whose canonical name it
/// shadows.
#[tokio::test]
async fn a_local_name_registered_by_another_process_wins_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = eng_with_alias(tmp.path()).await;
    assert_eq!(
        engine.local_domain_name("eng").await.as_deref(),
        Some("eng-knowledge"),
        "the table is built and maps the canonical name"
    );

    let mut on_disk = GlobalConfig::default();
    on_disk.domains.insert(
        "eng".to_string(),
        file_domain(tmp.path(), "eng-new", "eng-new", &[]),
    );
    crystalline_core::config::save_yaml(&tmp.path().join("config.yaml"), &on_disk).unwrap();

    let none = HashSet::new();
    assert_eq!(engine.localize_visible("eng", &none).await, "eng");
    let p = ReadParams {
        identifier: "crystalline://eng/x".to_string(),
        domain: Some("eng".to_string()),
        share_link: None,
        include_images: None,
    };
    let seen = engine.localized(&p, &none).await;
    assert_eq!(seen.domain.as_deref(), Some("eng"));
    assert_eq!(seen.identifier, "crystalline://eng/x");
    // The alias is untouched by the new registration.
    assert_eq!(
        engine.localize_visible("old-eng", &none).await,
        "eng-knowledge"
    );
}

// --- registration write-back ---------------------------------------

/// A folder holding a MANIFEST that declares `domain_name: declared`, not yet
/// registered in any engine's config.
fn declared_folder(dir: &Path, folder: &str, declared: &str) -> PathBuf {
    let root = dir.join(folder);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("MANIFEST.md"),
        crystalline_core::manifest_template(declared, TODAY),
    )
    .unwrap();
    root
}

/// A folder holding a MANIFEST with no `domain_name` line at all.
fn bare_manifest_folder(dir: &Path, folder: &str, title: &str) -> PathBuf {
    let root = dir.join(folder);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("MANIFEST.md"),
        format!(
            "---\ntype: manifest\ntitle: {title}\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: {TODAY}\n---\n\n# {title}\n\n## Scope\n\n- x\n\n## When to Use\n\n- x\n"
        ),
    )
    .unwrap();
    root
}

/// A nameless add of a folder whose MANIFEST declares `domain_name: platform`
/// adopts that name, records it `derived` and writes it into the saved
/// config file (the MANIFEST itself already declared it, so no MANIFEST
/// write happens).
#[tokio::test]
async fn nameless_add_adopts_the_manifest_name_as_derived() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = declared_folder(tmp.path(), "some-folder", "platform");
    let engine = engine(memory_store().await, tmp.path(), vec![]);

    let report = engine
        .domain_add_local(None, Some(folder.to_str().unwrap()))
        .await
        .unwrap();

    assert_eq!(report["domain"], "platform");
    assert_eq!(report["name_origin"], "derived");
    assert_eq!(report["shadowed"], false);
    assert!(report.get("note").is_none(), "{report}");

    let cfg: GlobalConfig =
        crystalline_core::config::load_yaml(&tmp.path().join("config.yaml")).unwrap();
    assert_eq!(
        cfg.domains["platform"].name_origin,
        Some(NameOrigin::Derived)
    );
}

/// The same MANIFEST-declared name, but `platform` is already registered
/// elsewhere: the newcomer steps to `platform-2`, still `derived`, and the
/// result reports the shadow with the one-sentence note. `platform` itself
/// keeps resolving to the first domain.
#[tokio::test]
async fn nameless_add_steps_around_a_taken_manifest_name_and_reports_the_shadow() {
    let tmp = tempfile::tempdir().unwrap();
    let first = file_domain(tmp.path(), "platform-folder", "platform", &[]);
    let engine = engine(memory_store().await, tmp.path(), vec![("platform", first)]);
    engine.sync(None).await.unwrap();

    let folder = declared_folder(tmp.path(), "second-folder", "platform");
    let report = engine
        .domain_add_local(None, Some(folder.to_str().unwrap()))
        .await
        .unwrap();

    assert_eq!(report["domain"], "platform-2");
    assert_eq!(report["name_origin"], "derived");
    assert_eq!(report["shadowed"], true);
    let note = report["note"].as_str().expect("a note is given");
    assert!(note.contains("platform"), "{note}");
    assert!(note.contains("platform-2"), "{note}");
    assert_eq!(
        engine.local_domain_name("platform").await.as_deref(),
        Some("platform"),
        "the local name always wins over a shadowed canonical claim"
    );

    // The second folder's own MANIFEST is untouched: it still declares
    // `platform`, not the stepped `platform-2`.
    let manifest = std::fs::read_to_string(folder.join("MANIFEST.md")).unwrap();
    assert!(manifest.contains("domain_name: platform\n"), "{manifest}");
}

/// An explicit name for a folder whose MANIFEST already declares a different
/// name registers under the explicit name, `explicit`, and never rewrites
/// the MANIFEST's own declared name.
#[tokio::test]
async fn an_explicit_name_does_not_rewrite_a_declared_manifest_name() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = declared_folder(tmp.path(), "ops-folder", "platform");
    let engine = engine(memory_store().await, tmp.path(), vec![]);

    let report = engine
        .domain_add_local(Some("ops"), Some(folder.to_str().unwrap()))
        .await
        .unwrap();

    assert_eq!(report["domain"], "ops");
    assert_eq!(report["name_origin"], "explicit");
    let manifest = std::fs::read_to_string(folder.join("MANIFEST.md")).unwrap();
    assert!(manifest.contains("domain_name: platform"), "{manifest}");
    assert!(!manifest.contains("domain_name: ops"), "{manifest}");
}

/// A nameless add of a folder whose MANIFEST declares no name at all falls
/// back to the folder's basename, `derived`, and writes that name back into
/// the MANIFEST that had none.
#[tokio::test]
async fn nameless_add_writes_the_basename_default_back_into_a_bare_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = bare_manifest_folder(tmp.path(), "My Notes", "My Notes");
    let engine = engine(memory_store().await, tmp.path(), vec![]);

    let report = engine
        .domain_add_local(None, Some(folder.to_str().unwrap()))
        .await
        .unwrap();

    assert_eq!(report["domain"], "my-notes");
    assert_eq!(report["name_origin"], "derived");
    let manifest = std::fs::read_to_string(folder.join("MANIFEST.md")).unwrap();
    assert!(
        manifest.contains("title: My Notes\ndomain_name: my-notes\npermalink: manifest\n"),
        "the name lands right after the title: {manifest}"
    );
}

/// The same nameless add over a MANIFEST that says `read_only: on` keeps the
/// file as the team wrote it: the basename default is the registration's name
/// and is not written back.
#[tokio::test]
async fn nameless_add_leaves_a_read_only_manifest_without_a_written_back_name() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = bare_manifest_folder(tmp.path(), "My Notes", "My Notes");
    let path = folder.join("MANIFEST.md");
    let locked =
        std::fs::read_to_string(&path)
            .unwrap()
            .replacen("\n---\n", "\nread_only: on\n---\n", 1);
    assert!(locked.contains("read_only: on"), "{locked}");
    std::fs::write(&path, &locked).unwrap();
    let engine = engine(memory_store().await, tmp.path(), vec![]);
    let (logs, _guard) = crate::support::capture_logs();

    let report = engine
        .domain_add_local(None, Some(folder.to_str().unwrap()))
        .await
        .unwrap();

    assert_eq!(report["domain"], "my-notes");
    assert_eq!(report["name_origin"], "derived");
    // The write view would refuse a locked domain anyway and the add would
    // swallow it as a warning; the write-back must not even try.
    assert!(
        !logs.any_contains("writing the domain name back"),
        "no write-back was attempted: {:?}",
        logs.lines()
    );
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(after, locked, "the MANIFEST bytes are unchanged");
    assert!(!after.contains("domain_name:"), "{after}");
}

/// A brand-new folder with no MANIFEST at all gets one scaffolded that
/// already carries the derived basename as its `domain_name`; the
/// write-back path itself has nothing left to do.
#[tokio::test]
async fn a_fresh_folder_scaffold_already_carries_the_derived_name() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("Brand New");
    let engine = engine(memory_store().await, tmp.path(), vec![]);

    let report = engine
        .domain_add_local(None, Some(folder.to_str().unwrap()))
        .await
        .unwrap();

    assert_eq!(report["manifest_created"], true);
    assert_eq!(report["name_origin"], "derived");
    let manifest = std::fs::read_to_string(folder.join("MANIFEST.md")).unwrap();
    assert!(manifest.contains("domain_name: brand-new"), "{manifest}");
}

/// A brand-new folder given an explicit name gets a scaffold that already
/// carries it, recorded `explicit`.
#[tokio::test]
async fn a_fresh_folder_named_explicitly_scaffolds_with_that_name() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("fresh");
    let engine = engine(memory_store().await, tmp.path(), vec![]);

    let report = engine
        .domain_add_local(Some("fresh"), Some(folder.to_str().unwrap()))
        .await
        .unwrap();

    assert_eq!(report["manifest_created"], true);
    assert_eq!(report["name_origin"], "explicit");
    let manifest = std::fs::read_to_string(folder.join("MANIFEST.md")).unwrap();
    assert!(manifest.contains("domain_name: fresh"), "{manifest}");
}

/// `domain_add_virtual` records `explicit` and the MANIFEST engram declares
/// the name - here entirely from the scaffold template, since a brand-new
/// virtual domain's MANIFEST always carries it already.
#[tokio::test]
async fn virtual_add_records_explicit_and_declares_its_name() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = engine(memory_store().await, tmp.path(), vec![]);

    let report = engine.domain_add_virtual("scratch").await.unwrap();

    assert_eq!(report["name_origin"], "explicit");
    assert_eq!(report["canonical_name"], "scratch");
    assert_eq!(report["shadowed"], false);
    let markdown = engine.manifest_markdown("scratch").await.unwrap();
    assert!(markdown.contains("domain_name: scratch"), "{markdown}");

    let cfg: GlobalConfig =
        crystalline_core::config::load_yaml(&tmp.path().join("config.yaml")).unwrap();
    assert_eq!(
        cfg.domains["scratch"].name_origin,
        Some(NameOrigin::Explicit)
    );
}

/// Re-adding an already-adopted registration is a no-op on the MANIFEST: the
/// first add writes `domain_name` back once, and the second, identical add
/// changes not one byte, with `name_origin` unchanged.
#[tokio::test]
async fn readding_an_adopted_registration_writes_nothing_twice() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = bare_manifest_folder(tmp.path(), "adopt-me", "Adopt Me");
    let engine = engine(memory_store().await, tmp.path(), vec![]);

    let first = engine
        .domain_add_local(None, Some(folder.to_str().unwrap()))
        .await
        .unwrap();
    let name = first["domain"].as_str().unwrap().to_string();
    let after_first = std::fs::read_to_string(folder.join("MANIFEST.md")).unwrap();
    assert!(
        after_first.contains(&format!("domain_name: {name}")),
        "{after_first}"
    );

    let second = engine
        .domain_add_local(Some(&name), Some(folder.to_str().unwrap()))
        .await
        .unwrap();
    assert_eq!(second["adopted"], true);
    assert_eq!(
        second["name_origin"], first["name_origin"],
        "name_origin kept"
    );
    let after_second = std::fs::read_to_string(folder.join("MANIFEST.md")).unwrap();
    assert_eq!(after_first, after_second, "no second write");
}

/// An explicit name that looks like a bare YAML number
/// (`1.0`) still round-trips as the string it is: the write-back writes it
/// quoted, so the declared name reads back exactly as given.
#[tokio::test]
async fn a_numeric_looking_explicit_name_round_trips_as_a_string() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = bare_manifest_folder(tmp.path(), "versioned", "Versioned");
    let engine = engine(memory_store().await, tmp.path(), vec![]);

    engine
        .domain_add_local(Some("1.0"), Some(folder.to_str().unwrap()))
        .await
        .unwrap();

    let source = std::fs::read_to_string(folder.join("MANIFEST.md")).unwrap();
    assert_eq!(
        crystalline_core::domain_name_of_source(&source).as_deref(),
        Some("1.0"),
        "{source}"
    );
}

// --- adoption after a sync ------------------------------------------

/// A config file on disk holding `domains`, and an engine over it with a
/// state directory, the way a daemon reads both at startup.
fn adopting_engine(store: SharedStore, dir: &Path, domains: Vec<(&str, DomainEntry)>) -> Engine {
    let mut cfg = GlobalConfig::default();
    for (name, entry) in domains {
        cfg.domains.insert(name.to_string(), entry);
    }
    let config_path = dir.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    Engine::new(store, cfg, None, Some(config_path)).with_state_dir(dir.join("state"))
}

/// The caller sequence every surface runs: a sync, then the adoption.
async fn sync_and_adopt(engine: &Engine) -> Value {
    engine.sync(None).await.unwrap();
    engine.adopt_domain_names().await.unwrap()
}

fn saved(dir: &Path) -> GlobalConfig {
    crystalline_core::config::load_yaml(&dir.join("config.yaml")).unwrap()
}

fn declare(root: &Path, name: &str) {
    std::fs::write(
        root.join("MANIFEST.md"),
        crystalline_core::manifest_template(name, TODAY),
    )
    .unwrap();
}

/// A derived local name follows a `domain_name` the MANIFEST gains: the
/// domain is renamed on this machine, stays derived, and keeps its old
/// local name as an alias.
#[tokio::test]
async fn a_derived_name_follows_a_new_manifest_name() {
    let tmp = tempfile::tempdir().unwrap();
    let root = bare_manifest_folder(tmp.path(), "eng", "Eng");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root.clone()).with_name_origin(NameOrigin::Derived),
        )],
    );
    sync_and_adopt(&engine).await;

    declare(&root, "platform");
    let report = sync_and_adopt(&engine).await;

    let cfg = saved(tmp.path());
    assert!(!cfg.domains.contains_key("eng"), "{report}");
    let entry = &cfg.domains["platform"];
    assert_eq!(entry.name_origin, Some(NameOrigin::Derived));
    assert!(entry.aliases.contains(&"eng".to_string()), "{entry:?}");
    assert_eq!(entry.canonical_seen.as_deref(), Some("platform"));
    let renamed = report
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["action"] == "renamed")
        .unwrap_or_else(|| panic!("a rename is reported: {report}"));
    assert_eq!(renamed["domain"], "platform", "{report}");
    assert_eq!(renamed["previous"], "eng", "{report}");
    assert_eq!(
        engine.local_domain_name("eng").await.as_deref(),
        Some("platform")
    );
}

/// Two adoptions after one MANIFEST change (the watcher's and a ctl `sync`'s)
/// run one after the other. The second one used to plan the same rename while
/// the first one was about to run it, find the rename slot taken and report
/// the rename as failed (and record the failure for `doctor`) while it was
/// landing: the CI flake of `this_machines_own_daemon_still_lines_names_up`.
/// Now it waits for the first one and finds nothing left to do.
#[tokio::test]
async fn a_second_adoption_waits_for_the_first_ones_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let root = bare_manifest_folder(tmp.path(), "eng", "Eng");
    let engine = Arc::new(adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root.clone()).with_name_origin(NameOrigin::Derived),
        )],
    ));
    sync_and_adopt(&engine).await;
    declare(&root, "platform");
    engine.sync(None).await.unwrap();

    let limit = std::time::Duration::from_secs(20);
    // The first adoption has planned the rename and not started it yet.
    let first_planned = engine.hold_next_adoption_after_plan();
    let first = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.adopt_domain_names().await })
    };
    tokio::time::timeout(limit, first_planned.reached())
        .await
        .expect("the first adoption plans the rename");

    let second_planned = engine.hold_next_adoption_after_plan();
    let entered = engine.adoptions_run();
    let second = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.adopt_domain_names().await })
    };
    tokio::time::timeout(limit, async {
        while engine.adoptions_run() == entered {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the second adoption starts");
    // A negative check: a slow machine can only make it pass, never fail.
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(300),
            second_planned.reached()
        )
        .await
        .is_err(),
        "the second adoption does not plan while the first one is unfinished"
    );

    first_planned.release();
    let first = first.await.unwrap().unwrap();
    tokio::time::timeout(limit, second_planned.reached())
        .await
        .expect("the second adoption plans once the first one is done");
    second_planned.release();
    let second = second.await.unwrap().unwrap();
    assert!(
        first
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["action"] == "renamed"),
        "{first}"
    );
    assert_eq!(second, serde_json::json!([]), "nothing is left to do");
    let cfg = saved(tmp.path());
    assert!(cfg.domains.contains_key("platform"), "{cfg:?}");
    assert!(!cfg.domains.contains_key("eng"), "{cfg:?}");
}

/// An adoption never writes over a configuration file that does not parse.
/// It used to fall back to the engine's snapshot and save that, which put a
/// good file over one a person was editing by hand, and over the broken one
/// `crystalline status` was about to report (one way the CI flake of
/// `status_still_answers_over_a_config_it_cannot_parse` happened). It answers
/// an error instead, and the pass after the file parses again lines the name
/// up.
#[tokio::test]
async fn an_adoption_leaves_a_configuration_that_does_not_parse_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = bare_manifest_folder(tmp.path(), "eng", "Eng");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root).with_name_origin(NameOrigin::Explicit),
        )],
    );
    engine.sync(None).await.unwrap();
    let path = tmp.path().join("config.yaml");
    let good = std::fs::read_to_string(&path).unwrap();
    let broken = "domains: [unclosed\n";
    std::fs::write(&path, broken).unwrap();

    let err = engine.adopt_domain_names().await.unwrap_err();
    assert!(err.to_string().contains("left as it is"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

    std::fs::write(&path, good).unwrap();
    engine.adopt_domain_names().await.unwrap();
    assert_eq!(
        saved(tmp.path()).domains["eng"].canonical_seen.as_deref(),
        Some("eng")
    );
}

/// The error of a failed adoption is kept, and the name report says it later
/// to whoever asks. The answer of the owner's own call names the config file,
/// the kept text does not.
#[tokio::test]
async fn a_kept_adoption_error_does_not_name_the_config_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = bare_manifest_folder(tmp.path(), "eng", "Eng");
    let engine = Arc::new(adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root.clone()).with_name_origin(NameOrigin::Derived),
        )],
    ));
    sync_and_adopt(&engine).await;
    declare(&root, "platform");
    engine.sync(None).await.unwrap();

    let planned = engine.hold_next_adoption_after_plan();
    let adoption = {
        let engine = engine.clone();
        tokio::spawn(crystalline_engine::owner_call::within(async move {
            engine.adopt_domain_names().await
        }))
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), planned.reached())
        .await
        .expect("the adoption plans the rename");
    let path = tmp.path().join("config.yaml");
    let good = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, "domains: [unclosed\n").unwrap();
    planned.release();
    let report = adoption.await.unwrap().unwrap();
    let failed = report
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["action"] == "failed")
        .unwrap_or_else(|| panic!("the rename fails: {report}"));
    let answered = failed["error"].as_str().unwrap();
    assert!(answered.contains("config.yaml"), "{answered}");

    std::fs::write(&path, good).unwrap();
    let kept = engine.name_report().await.unwrap().to_string();
    assert!(
        kept.contains("the last rename to 'platform' failed"),
        "{kept}"
    );
    assert!(!kept.contains("config.yaml"), "{kept}");
}

/// A settings write over a configuration file that does not parse refuses and
/// leaves the file alone, like the adoption above: every configuration write
/// loads the file the same way, so none of them saves the engine's snapshot
/// over a broken file `crystalline status` is about to report. Once the file
/// parses again, the same write lands.
#[tokio::test]
async fn a_settings_write_leaves_a_configuration_that_does_not_parse_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = bare_manifest_folder(tmp.path(), "eng", "Eng");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root).with_name_origin(NameOrigin::Explicit),
        )],
    );
    engine.sync(None).await.unwrap();
    let path = tmp.path().join("config.yaml");
    let good = std::fs::read_to_string(&path).unwrap();
    let broken = "domains: [unclosed\n";
    std::fs::write(&path, broken).unwrap();

    let set = crystalline_service::engine::ConfigureAction::Set {
        key: "github.enabled".into(),
        value: "true".into(),
    };
    let err = engine.configure(&set).await.unwrap_err();
    assert!(err.to_string().contains("left as it is"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

    std::fs::write(&path, good).unwrap();
    engine.configure(&set).await.unwrap();
    assert_eq!(saved(tmp.path()).github.and_then(|g| g.enabled), Some(true));
}

/// An engine that does not hold this machine's state directory (a one-shot
/// command while the daemon runs) adopts no name and renames nothing: an
/// adoption moves the machine's state and configuration, which only the
/// holder does. Holding it again, the same engine adopts.
#[tokio::test]
async fn an_engine_without_the_state_directory_adopts_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = bare_manifest_folder(tmp.path(), "eng", "Eng");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root.clone()).with_name_origin(NameOrigin::Derived),
        )],
    );
    sync_and_adopt(&engine).await;
    declare(&root, "platform");

    engine.set_holds_state_dir(false);
    let report = sync_and_adopt(&engine).await;
    assert_eq!(report, serde_json::json!([]), "{report}");
    let cfg = saved(tmp.path());
    assert!(
        cfg.domains.contains_key("eng") && !cfg.domains.contains_key("platform"),
        "{:?}",
        cfg.domains.keys()
    );
    let refused = engine
        .rename_domain_local(
            "eng",
            "platform",
            NameOrigin::Explicit,
            &Scope::Unrestricted,
        )
        .await
        .expect_err("a rename needs the state directory");
    assert!(
        refused
            .to_string()
            .contains("holds this machine's state directory"),
        "{refused}"
    );

    engine.set_holds_state_dir(true);
    sync_and_adopt(&engine).await;
    assert!(saved(tmp.path()).domains.contains_key("platform"));
}

/// An explicit local name is kept; the declared name resolves to it.
#[tokio::test]
async fn an_explicit_name_is_kept_and_the_canonical_resolves_to_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = declared_folder(tmp.path(), "eng", "platform");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root).with_name_origin(NameOrigin::Explicit),
        )],
    );

    sync_and_adopt(&engine).await;

    let cfg = saved(tmp.path());
    assert!(!cfg.domains.contains_key("platform"));
    let entry = &cfg.domains["eng"];
    assert_eq!(entry.name_origin, Some(NameOrigin::Explicit));
    assert_eq!(entry.canonical_seen.as_deref(), Some("platform"));
    assert_eq!(
        engine.local_domain_name("platform").await.as_deref(),
        Some("eng")
    );
    assert_eq!(
        entry.rename_question, None,
        "the first sight of a declared name is no rename"
    );
}

// --- the rename question ----------------------------------------------

/// An explicit domain `eng` whose MANIFEST declares `eng`, adopted once, so
/// the machine has seen `eng` as its canonical name. A note links to it as
/// `eng`, so a rename of its declared name leaves a link to respell and the
/// question stays open.
async fn adopted_explicit_eng(tmp: &Path) -> (Engine, PathBuf) {
    let root = declared_folder(tmp, "eng", "eng");
    std::fs::write(
        root.join("note.md"),
        "---\ntype: engram\ntitle: Note\npermalink: note\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Note\n\nSee [[eng:note]].\n",
    )
    .unwrap();
    let engine = adopting_engine(
        memory_store().await,
        tmp,
        vec![(
            "eng",
            DomainEntry::file(root.clone()).with_name_origin(NameOrigin::Explicit),
        )],
    );
    sync_and_adopt(&engine).await;
    assert_eq!(
        saved(tmp).domains["eng"].canonical_seen.as_deref(),
        Some("eng")
    );
    (engine, root)
}

/// A hand edit of an explicit domain's `domain_name` keeps the local name
/// and records a pending question: from the name seen before to the new one.
#[tokio::test]
async fn a_hand_edited_explicit_name_records_a_question() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, root) = adopted_explicit_eng(tmp.path()).await;

    declare(&root, "platform");
    let report = sync_and_adopt(&engine).await;

    let cfg = saved(tmp.path());
    let question = cfg.domains["eng"]
        .rename_question
        .clone()
        .unwrap_or_else(|| panic!("a question is recorded: {report}"));
    assert_eq!(question.from, "eng");
    assert_eq!(question.to, "platform");
    assert_eq!(question.answered, None);
    assert!(
        crystalline_core::time::parse_rfc3339(&question.seen_at).is_some(),
        "{}",
        question.seen_at
    );
    assert_eq!(engine.rename_question("eng"), Some(question));
    assert_eq!(
        cfg.domains["eng"].canonical_seen.as_deref(),
        Some("platform")
    );
}

/// A derived name is renamed locally, as before, and nobody is asked.
#[tokio::test]
async fn a_derived_name_records_none() {
    let tmp = tempfile::tempdir().unwrap();
    let root = declared_folder(tmp.path(), "eng", "eng");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root.clone()).with_name_origin(NameOrigin::Derived),
        )],
    );
    sync_and_adopt(&engine).await;

    declare(&root, "platform");
    let report = sync_and_adopt(&engine).await;

    let cfg = saved(tmp.path());
    assert!(cfg.domains.contains_key("platform"), "{report}");
    assert_eq!(cfg.domains["platform"].rename_question, None);
    assert_eq!(engine.rename_question("platform"), None);
}

/// A name changed back to the one the question started from drops it.
#[tokio::test]
async fn changing_the_name_back_drops_the_question() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, root) = adopted_explicit_eng(tmp.path()).await;
    declare(&root, "platform");
    sync_and_adopt(&engine).await;
    assert!(engine.rename_question("eng").is_some());

    declare(&root, "eng");
    sync_and_adopt(&engine).await;

    assert_eq!(saved(tmp.path()).domains["eng"].rename_question, None);
    assert_eq!(engine.rename_question("eng"), None);
}

/// A question already answered "keep" for the same new name (the MANIFEST
/// editor's "Save without renaming") is left as it is and asks nothing.
#[tokio::test]
async fn a_question_answered_keep_is_not_asked_again() {
    let tmp = tempfile::tempdir().unwrap();
    let root = declared_folder(tmp.path(), "eng", "platform");
    let answered = RenameQuestion {
        from: "eng".to_string(),
        to: "platform".to_string(),
        seen_at: "2026-01-01T00:00:00+00:00".to_string(),
        answered: Some(RenameAnswer::Keep),
    };
    let mut entry = DomainEntry::file(root).with_name_origin(NameOrigin::Explicit);
    entry.canonical_seen = Some("eng".to_string());
    entry.rename_question = Some(answered.clone());
    let engine = adopting_engine(memory_store().await, tmp.path(), vec![("eng", entry)]);

    sync_and_adopt(&engine).await;
    sync_and_adopt(&engine).await;

    let cfg = saved(tmp.path());
    assert_eq!(cfg.domains["eng"].rename_question, Some(answered));
    assert_eq!(
        cfg.domains["eng"].canonical_seen.as_deref(),
        Some("platform")
    );
    assert_eq!(engine.rename_question("eng"), None);
}

/// A read-only instance writes no configuration, so it records no question.
#[tokio::test]
async fn a_read_only_instance_records_none() {
    let tmp = tempfile::tempdir().unwrap();
    let root = declared_folder(tmp.path(), "eng", "platform");
    let mut entry = DomainEntry::file(root).with_name_origin(NameOrigin::Explicit);
    entry.canonical_seen = Some("eng".to_string());
    let engine = adopting_engine(memory_store().await, tmp.path(), vec![("eng", entry)])
        .with_read_only(true);

    sync_and_adopt(&engine).await;

    assert_eq!(saved(tmp.path()).domains["eng"].rename_question, None);
    assert_eq!(engine.rename_question("eng"), None);
}

/// The listing names an open question on its domain's row, and `null` on
/// every other row.
#[tokio::test]
async fn list_domains_names_the_pending_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, root) = adopted_explicit_eng(tmp.path()).await;
    declare(&root, "platform");
    sync_and_adopt(&engine).await;
    let question = engine.rename_question("eng").unwrap();

    let listed = listed_domains(&engine).await;

    assert_eq!(
        domain_row(&listed, "eng")["rename_pending"],
        serde_json::json!({
            "from": "eng",
            "to": "platform",
            "seen_at": question.seen_at,
        })
    );

    declare(&root, "eng");
    sync_and_adopt(&engine).await;
    let listed = listed_domains(&engine).await;
    let row = domain_row(&listed, "eng");
    assert!(
        row.get("rename_pending").is_some_and(Value::is_null),
        "{row}"
    );
}

/// A declared name another domain registers here is left shadowed: the
/// derived domain keeps its name, quietly and with nothing written, and
/// takes the name on the first sync after the other domain is gone.
#[tokio::test]
async fn a_taken_name_is_left_shadowed_until_it_is_free() {
    let tmp = tempfile::tempdir().unwrap();
    // `ops` holds the name as its local name and declares none of its own.
    let ops = bare_manifest_folder(tmp.path(), "ops", "Ops");
    let eng = declared_folder(tmp.path(), "eng", "ops");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![
            (
                "ops",
                DomainEntry::file(ops).with_name_origin(NameOrigin::Explicit),
            ),
            (
                "eng",
                DomainEntry::file(eng).with_name_origin(NameOrigin::Derived),
            ),
        ],
    );

    let report = sync_and_adopt(&engine).await;
    assert_eq!(
        report,
        serde_json::json!([{
            "domain": "eng", "canonical": "ops", "action": "shadowed", "held_by": "ops"
        }]),
        "{report}"
    );

    let cfg = saved(tmp.path());
    assert!(cfg.domains.contains_key("eng") && cfg.domains.contains_key("ops"));
    assert_eq!(
        cfg.domains["eng"].canonical_seen, None,
        "a shadowed name is not recorded as seen, so it is adopted once free"
    );
    assert!(engine.name_table_now().await.is_shadowed("eng"));
    assert_eq!(
        engine.local_domain_name("ops").await.as_deref(),
        Some("ops")
    );

    // A second pass changes nothing on disk.
    let config_bytes = std::fs::read(tmp.path().join("config.yaml")).unwrap();
    sync_and_adopt(&engine).await;
    assert_eq!(
        std::fs::read(tmp.path().join("config.yaml")).unwrap(),
        config_bytes
    );

    // The other claimant gives the name up (renamed here, so `ops` is left
    // to it only as an alias, which a declared name outranks): the next sync
    // adopts the name.
    engine
        .rename_domain_local(
            "ops",
            "operations",
            NameOrigin::Explicit,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let report = sync_and_adopt(&engine).await;
    let cfg = saved(tmp.path());
    assert!(!cfg.domains.contains_key("eng"), "{report}");
    let entry = &cfg.domains["ops"];
    assert_eq!(entry.name_origin, Some(NameOrigin::Derived));
    assert!(entry.aliases.contains(&"eng".to_string()), "{entry:?}");
    assert_eq!(entry.canonical_seen.as_deref(), Some("ops"));
}

/// A changed canonical name: the previous one becomes an alias and the
/// derived domain follows the new one.
#[tokio::test]
async fn a_changed_canonical_keeps_the_previous_one_as_an_alias() {
    let tmp = tempfile::tempdir().unwrap();
    let root = declared_folder(tmp.path(), "eng", "platform");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root.clone()).with_name_origin(NameOrigin::Derived),
        )],
    );
    sync_and_adopt(&engine).await;
    assert!(saved(tmp.path()).domains.contains_key("platform"));

    declare(&root, "core");
    sync_and_adopt(&engine).await;

    let cfg = saved(tmp.path());
    assert!(!cfg.domains.contains_key("platform"));
    let entry = &cfg.domains["core"];
    assert_eq!(entry.name_origin, Some(NameOrigin::Derived));
    assert!(entry.aliases.contains(&"platform".to_string()), "{entry:?}");
    assert!(entry.aliases.contains(&"eng".to_string()), "{entry:?}");
    assert_eq!(entry.canonical_seen.as_deref(), Some("core"));
    assert_eq!(
        engine.local_domain_name("platform").await.as_deref(),
        Some("core")
    );
}

/// A domain an environment variable defines is never renamed, and nothing
/// about it is written to the config file.
#[tokio::test]
async fn an_environment_domain_is_never_renamed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = declared_folder(tmp.path(), "envdom", "platform");
    let overlay = crystalline_service::EnvOverlay::from_vars(vec![(
        "CRYSTALLINE_DOMAIN_ENVDOM".to_string(),
        root.display().to_string(),
    )])
    .unwrap();
    let engine =
        adopting_engine(memory_store().await, tmp.path(), vec![]).with_env_overlay(overlay);

    let report = sync_and_adopt(&engine).await;

    assert_eq!(report, serde_json::json!([]), "{report}");
    let cfg = saved(tmp.path());
    assert!(cfg.domains.is_empty(), "{:?}", cfg.domains.keys());
    assert_eq!(
        engine.local_domain_name("platform").await.as_deref(),
        Some("envdom")
    );
}

/// The one-time catch-up for a config written before 0.20.0: every entry
/// gets its name origin inferred, local file domains declare their name in
/// their MANIFEST and a virtual domain in its database MANIFEST, team domains never get one written (explicit or derived), and a
/// second pass writes nothing.
#[tokio::test]
async fn the_catch_up_infers_every_origin_once_and_writes_local_manifests_only() {
    let tmp = tempfile::tempdir().unwrap();
    let eng = bare_manifest_folder(tmp.path(), "eng", "Eng");
    let notes = bare_manifest_folder(tmp.path(), "notes", "Notes");
    let kb = bare_manifest_folder(tmp.path(), "kb", "Kb");
    let handbook = bare_manifest_folder(tmp.path(), "hb", "Handbook");
    let team = |root: PathBuf, repo: &str| DomainEntry {
        origin: Some(crystalline_core::config::OriginConfig {
            repo: repo.to_string(),
            path: None,
            branch: None,
            poll_secs: None,
        }),
        ..DomainEntry::file(root)
    };
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![
            ("eng", DomainEntry::file(eng.clone())),
            ("my-notes", DomainEntry::file(notes.clone())),
            ("kb", team(kb.clone(), "acme/kb")),
            ("handbook", team(handbook.clone(), "acme/eng-handbook")),
            ("scratch", DomainEntry::virtual_domain()),
        ],
    );
    // The virtual domain's MANIFEST lives in the database and, from before
    // 0.20.0, declares no name.
    engine
        .scaffold_virtual_manifest(
            "scratch",
            "---\ntype: manifest\ntitle: Scratch\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Scratch\n\n## Scope\n\n- x\n\n## When to Use\n\n- x\n",
        )
        .await
        .unwrap();
    let scratch_before = engine.manifest_markdown("scratch").await.unwrap();
    assert!(!scratch_before.contains("domain_name"), "{scratch_before}");
    let kb_before = std::fs::read(kb.join("MANIFEST.md")).unwrap();
    let handbook_before = std::fs::read(handbook.join("MANIFEST.md")).unwrap();

    sync_and_adopt(&engine).await;

    let cfg = saved(tmp.path());
    let origin = |name: &str| cfg.domains[name].name_origin;
    assert_eq!(origin("eng"), Some(NameOrigin::Derived));
    assert_eq!(origin("my-notes"), Some(NameOrigin::Explicit));
    assert_eq!(origin("kb"), Some(NameOrigin::Derived));
    assert_eq!(origin("handbook"), Some(NameOrigin::Explicit));
    assert_eq!(origin("scratch"), Some(NameOrigin::Explicit));
    let scratch = engine.manifest_markdown("scratch").await.unwrap();
    assert_eq!(
        crystalline_core::domain_name_of_source(&scratch).as_deref(),
        Some("scratch"),
        "the database MANIFEST declares the name: {scratch}"
    );
    assert_eq!(
        engine.local_domain_name("scratch").await.as_deref(),
        Some("scratch")
    );
    let declared = |root: &Path| {
        crystalline_core::domain_name_of_source(
            &std::fs::read_to_string(root.join("MANIFEST.md")).unwrap(),
        )
    };
    assert_eq!(declared(&eng).as_deref(), Some("eng"));
    assert_eq!(declared(&notes).as_deref(), Some("my-notes"));
    assert_eq!(std::fs::read(kb.join("MANIFEST.md")).unwrap(), kb_before);
    assert_eq!(
        std::fs::read(handbook.join("MANIFEST.md")).unwrap(),
        handbook_before,
        "an explicit team domain gets no automatic write either"
    );

    let config_bytes = std::fs::read(tmp.path().join("config.yaml")).unwrap();
    let roots = [&eng, &notes, &kb, &handbook];
    let manifests: Vec<Vec<u8>> = roots
        .iter()
        .map(|root| std::fs::read(root.join("MANIFEST.md")).unwrap())
        .collect();
    let again = sync_and_adopt(&engine).await;
    assert_eq!(again, serde_json::json!([]), "{again}");
    assert_eq!(
        std::fs::read(tmp.path().join("config.yaml")).unwrap(),
        config_bytes,
        "the second pass writes nothing"
    );
    for (root, before) in roots.iter().zip(manifests) {
        assert_eq!(std::fs::read(root.join("MANIFEST.md")).unwrap(), before);
    }
    assert_eq!(
        engine.manifest_markdown("scratch").await.unwrap(),
        scratch,
        "nor into the database MANIFEST"
    );
}

/// The rename an adoption runs syncs the renamed domain, and that sync never
/// runs an adoption of its own: only the surfaces that call
/// `adopt_domain_names` after their sync do.
#[tokio::test]
async fn a_rename_and_its_sync_never_run_an_adoption() {
    let tmp = tempfile::tempdir().unwrap();
    let root = declared_folder(tmp.path(), "eng", "eng");
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "eng",
            DomainEntry::file(root.clone()).with_name_origin(NameOrigin::Derived),
        )],
    );
    engine.sync(None).await.unwrap();
    engine
        .rename_domain_local("eng", "moved", NameOrigin::Derived, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(engine.adoptions_run(), 0);

    declare(&root, "platform");
    engine.sync(None).await.unwrap();
    assert_eq!(engine.adoptions_run(), 0, "a sync alone adopts nothing");
    let report = engine.adopt_domain_names().await.unwrap();
    assert!(
        saved(tmp.path()).domains.contains_key("platform"),
        "{report}"
    );
    assert_eq!(
        engine.adoptions_run(),
        1,
        "the adoption's own rename and its sync run no second one"
    );
}

// --- list_domains name fields --------------------------------------

async fn listed_domains(engine: &Engine) -> Value {
    engine
        .list_domains(
            &ListDomainsParams {
                include_routing: false,
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap()
}

fn domain_row<'a>(listed: &'a Value, name: &str) -> &'a Value {
    listed["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == name)
        .unwrap_or_else(|| panic!("no '{name}' row in {listed}"))
}

/// A plain domain, whose MANIFEST declares no `domain_name` of its own: the
/// canonical name is the local name, it carries no aliases, is not shadowed
/// and is not being renamed.
#[tokio::test]
async fn list_domains_reports_name_fields_for_a_plain_domain() {
    let tmp = tempfile::tempdir().unwrap();
    let root = bare_manifest_folder(tmp.path(), "eng", "Eng");
    let engine = engine(
        memory_store().await,
        tmp.path(),
        vec![("eng", DomainEntry::file(root))],
    );
    engine.sync(None).await.unwrap();

    let listed = listed_domains(&engine).await;
    let row = domain_row(&listed, "eng");
    assert_eq!(row["canonical_name"], "eng", "{row}");
    assert_eq!(row["aliases"], serde_json::json!([]), "{row}");
    assert_eq!(row["shadowed"], false, "{row}");
    assert_eq!(row["renaming"], false, "{row}");
    assert_eq!(
        row["name_origin"],
        Value::Null,
        "a legacy entry nothing has inferred yet: {row}"
    );
}

/// A domain registered under one local name whose MANIFEST declares a
/// different, free `domain_name`: the listing reports the declared name as
/// `canonical_name` while the domain stays registered under its local name
/// (a sync alone never adopts it), and it is not shadowed.
#[tokio::test]
async fn list_domains_reports_the_canonical_name_of_a_declared_domain() {
    let tmp = tempfile::tempdir().unwrap();
    let root = declared_folder(tmp.path(), "eng-folder", "eng");
    let engine = engine(
        memory_store().await,
        tmp.path(),
        vec![("eng-old", DomainEntry::file(root))],
    );
    engine.sync(None).await.unwrap();

    let listed = listed_domains(&engine).await;
    let row = domain_row(&listed, "eng-old");
    assert_eq!(row["canonical_name"], "eng", "{row}");
    assert_eq!(row["shadowed"], false, "{row}");
    assert_eq!(row["renaming"], false, "{row}");
}

/// Two domains where one's declared `domain_name` is already another
/// domain's local name: the claiming domain is shadowed, and the listing says
/// so with a bare bool, naming no domain.
#[tokio::test]
async fn list_domains_reports_a_shadowed_domain() {
    let tmp = tempfile::tempdir().unwrap();
    let ops = bare_manifest_folder(tmp.path(), "ops", "Ops");
    let eng = declared_folder(tmp.path(), "eng", "ops");
    let engine = engine(
        memory_store().await,
        tmp.path(),
        vec![
            ("ops", DomainEntry::file(ops)),
            ("eng", DomainEntry::file(eng)),
        ],
    );
    engine.sync(None).await.unwrap();

    let listed = listed_domains(&engine).await;
    let shadowed_row = domain_row(&listed, "eng");
    assert_eq!(shadowed_row["canonical_name"], "ops", "{shadowed_row}");
    assert_eq!(shadowed_row["shadowed"], true, "{shadowed_row}");
    assert!(
        shadowed_row.get("note").is_none(),
        "the listing carries a bare bool, no explanatory note naming the domain holding the \
         name: {shadowed_row}"
    );

    let holder_row = domain_row(&listed, "ops");
    assert_eq!(holder_row["canonical_name"], "ops", "{holder_row}");
    assert_eq!(holder_row["shadowed"], false, "{holder_row}");
}

/// The same pair, with the domain holding the name private to its owner: a
/// caller who cannot see it reads `shadowed: false` on the claiming domain,
/// since `true` would tell them a domain of that name exists here, while the
/// machine owner and the holder's owner, who see both, still read `true`.
#[tokio::test]
async fn list_domains_says_shadowed_only_when_the_caller_sees_the_holder() {
    use crystalline_service::DomainAccess;
    use crystalline_service::rest::{AuthStore, Role};

    let tmp = tempfile::tempdir().unwrap();
    let ops = bare_manifest_folder(tmp.path(), "ops", "Ops");
    let eng = declared_folder(tmp.path(), "eng", "ops");
    let engine = engine(
        memory_store().await,
        tmp.path(),
        vec![
            ("ops", DomainEntry::file(ops)),
            ("eng", DomainEntry::file(eng)),
        ],
    );
    let auth = AuthStore::open(&tmp.path().join("web-auth.db"))
        .await
        .unwrap();
    for (login, role) in [("ada", Role::Editor), ("bob", Role::Editor)] {
        auth.add_user(login, login, None, role, "pw12345678")
            .await
            .unwrap();
    }
    auth.set_domain_visibility("ops", true, "ada")
        .await
        .unwrap();
    engine.set_domain_access(Arc::new(DomainAccess::new(Arc::new(auth))));
    engine.sync(None).await.unwrap();

    let listed_as = |scope: Scope| {
        let engine = &engine;
        async move {
            engine
                .list_domains(
                    &ListDomainsParams {
                        include_routing: false,
                    },
                    &scope,
                )
                .await
                .unwrap()
        }
    };

    let bob = listed_as(Scope::User {
        account: "bob".to_string(),
        admin: false,
    })
    .await;
    assert!(
        bob["domains"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["name"] != "ops"),
        "bob does not see the private holder: {bob}"
    );
    let row = domain_row(&bob, "eng");
    assert_eq!(row["canonical_name"], "ops", "{row}");
    assert_eq!(
        row["shadowed"], false,
        "a hidden holder is never hinted at: {row}"
    );

    let machine = listed_as(Scope::Unrestricted).await;
    assert_eq!(domain_row(&machine, "eng")["shadowed"], true, "{machine}");

    let owner = listed_as(Scope::User {
        account: "ada".to_string(),
        admin: false,
    })
    .await;
    assert_eq!(domain_row(&owner, "eng")["shadowed"], true, "{owner}");
}

// --- name table refresh paths ------------------------------------------------

/// A full sync of a domain whose MANIFEST was deleted releases the canonical
/// name it declared; its machine-local alias stays.
#[tokio::test]
async fn a_full_sync_after_the_manifest_is_deleted_releases_the_name() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = eng_with_alias(tmp.path()).await;
    assert_eq!(
        engine.local_domain_name("eng").await.as_deref(),
        Some("eng-knowledge")
    );
    std::fs::remove_file(tmp.path().join("eng-knowledge/MANIFEST.md")).unwrap();
    engine.sync(Some("eng-knowledge")).await.unwrap();
    assert_eq!(engine.local_domain_name("eng").await, None);
    assert_eq!(
        engine.local_domain_name("old-eng").await.as_deref(),
        Some("eng-knowledge")
    );
}

/// Removing a domain releases its canonical name and its aliases at once,
/// in the table and in the index's spellings.
#[tokio::test]
async fn removing_a_domain_releases_its_canonical_name() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = eng_with_alias(tmp.path()).await;
    let spelled = |spellings: Vec<(String, crystalline_index::DomainId)>, name: &str| {
        spellings.iter().any(|(s, _)| s == name)
    };
    assert!(spelled(
        engine
            .store()
            .lock()
            .await
            .domain_spellings()
            .await
            .unwrap(),
        "eng"
    ));

    engine.domain_remove("eng-knowledge").await.unwrap();
    assert_eq!(engine.local_domain_name("eng").await, None);
    assert_eq!(engine.local_domain_name("old-eng").await, None);
    assert_eq!(
        engine.local_domain_name("ops").await.as_deref(),
        Some("ops")
    );
    let spellings = engine
        .store()
        .lock()
        .await
        .domain_spellings()
        .await
        .unwrap();
    assert!(!spelled(spellings.clone(), "eng"), "{spellings:?}");
    assert!(!spelled(spellings, "old-eng"));
}

/// An alias the table has to ignore is warned about once, when it first
/// becomes ignored, not on every rebuild after that.
#[tokio::test(flavor = "current_thread")]
async fn an_ignored_alias_is_warned_about_once() {
    let tmp = tempfile::tempdir().unwrap();
    let mut eng = file_domain(tmp.path(), "eng-knowledge", "eng", &[]);
    // `ops` is another domain's local name, so this alias resolves nowhere.
    eng.aliases = vec!["ops".to_string()];
    let ops = file_domain(tmp.path(), "ops", "ops", &[]);
    let engine = engine(
        memory_store().await,
        tmp.path(),
        vec![("eng-knowledge", eng), ("ops", ops)],
    );
    let (logs, _guard) = crate::support::capture_logs();
    engine.sync(None).await.unwrap();
    engine.refresh_names().await;
    engine.sync(None).await.unwrap();
    engine.refresh_names().await;
    let warned = logs
        .lines()
        .iter()
        .filter(|l| l.contains("alias 'ops' of domain 'eng-knowledge' is ignored"))
        .count();
    assert_eq!(warned, 1, "{:?}", logs.lines());
}

/// Where the one outbound reference of `domain`/`permalink` lands, as
/// `(domain, permalink)`, read from the index's graph.
async fn bound_to(store: &SharedStore, domain: &str, permalink: &str) -> Option<(String, String)> {
    let store = store.lock().await;
    let source = store.lookup_id(domain, permalink).await.unwrap().unwrap();
    let slice = store.neighbors(&[source], 1, None).await.unwrap();
    slice
        .nodes
        .into_iter()
        .find(|n| n.id != source)
        .map(|n| (n.domain, n.permalink))
}

/// `[[ops:Runbook]]` written where `ops` is not registered stays unresolved,
/// even though home holds a Runbook. Registering `ops` through the engine heals
/// it at once: the link in home binds to the ops Runbook without waiting for
/// home's next sync or write.
#[tokio::test]
async fn registering_the_domain_a_prefix_names_heals_the_link_at_home() {
    let tmp = tempfile::tempdir().unwrap();
    let store = memory_store().await;
    let home = file_domain(
        tmp.path(),
        "home",
        "home",
        &[
            ("runbook.md", engram("Runbook", "runbook", "home runbook")),
            ("src.md", engram("Src", "src", "See [[ops:Runbook]].")),
        ],
    );
    let engine = engine(store.clone(), tmp.path(), vec![("home", home)]);
    engine.sync(None).await.unwrap();
    assert!(
        !link_resolved(&engine, "home", "src").await,
        "`ops` names no domain, and home's own Runbook does not answer"
    );

    let ops = tmp.path().join("ops");
    std::fs::create_dir_all(&ops).unwrap();
    std::fs::write(
        ops.join("runbook.md"),
        engram("Runbook", "runbook", "ops runbook"),
    )
    .unwrap();
    engine
        .domain_add_local(Some("ops"), Some(ops.to_str().unwrap()))
        .await
        .unwrap();

    assert!(link_resolved(&engine, "home", "src").await);
    assert_eq!(
        bound_to(&store, "home", "src").await,
        Some(("ops".to_string(), "runbook".to_string()))
    );
}

/// The same for a virtual domain: registering `ops` with its scaffolded
/// MANIFEST engram heals `[[ops:manifest]]` in home at once, though home holds
/// a MANIFEST of its own under that permalink.
#[tokio::test]
async fn registering_a_virtual_domain_a_prefix_names_heals_the_link_at_home() {
    let tmp = tempfile::tempdir().unwrap();
    let store = memory_store().await;
    let home = file_domain(
        tmp.path(),
        "home",
        "home",
        &[("src.md", engram("Src", "src", "See [[ops:manifest]]."))],
    );
    let engine = engine(store.clone(), tmp.path(), vec![("home", home)]);
    engine.sync(None).await.unwrap();
    assert!(!link_resolved(&engine, "home", "src").await);

    engine.domain_add_virtual("ops").await.unwrap();

    assert!(link_resolved(&engine, "home", "src").await);
    assert_eq!(
        bound_to(&store, "home", "src").await,
        Some(("ops".to_string(), "manifest".to_string()))
    );
}

/// What an index upgrade unbinds is bound again by the engine's startup pass,
/// in a virtual domain too, which never syncs from disk. The upgrade is stood in
/// for by the reset that unbinds every reference spelled `typo`: the same rows,
/// left pending the same way.
#[tokio::test]
async fn the_startup_pass_binds_what_an_upgrade_left_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let store = memory_store().await;
    let engine = engine(
        store.clone(),
        tmp.path(),
        vec![("scratch", DomainEntry::virtual_domain())],
    );
    engine.domain_add_virtual("scratch").await.unwrap();
    for (title, body) in [
        ("Foo", "the bare target"),
        ("typo:Foo", "the whole bracket text"),
        ("Src", "See [[typo:Foo]]."),
    ] {
        engine
            .write_engram(&WriteParams {
                path: None,
                base64: None,
                domain: "scratch".to_string(),
                title: title.to_string(),
                content: Some(body.to_string()),
                folder: None,
                engram_type: None,
                tags: vec![],
                status: None,
                metadata: None,
                overwrite: false,
                share_link: None,
                model: None,
                expected_checksum: None,
            })
            .await
            .unwrap();
    }
    let raw = Some(("scratch".to_string(), "typo-foo".to_string()));
    assert_eq!(bound_to(&store, "scratch", "src").await, raw);

    let unbound = store
        .lock()
        .await
        .reset_references_to_spellings(&["typo".to_string()])
        .await
        .unwrap();
    assert_eq!(unbound, 1);
    assert_eq!(bound_to(&store, "scratch", "src").await, None);

    engine.settle_after_initial_sync().await;
    assert_eq!(bound_to(&store, "scratch", "src").await, raw);
}

/// "Save without renaming" in the MANIFEST editor: a save that changes the
/// declared name and asks to keep the links records the question as already
/// answered, so the adoption after the next sync asks nothing.
#[tokio::test]
async fn a_save_with_rename_keep_records_no_open_question() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, root) = adopted_explicit_eng(tmp.path()).await;
    let before = std::fs::read_to_string(root.join("MANIFEST.md")).unwrap();
    let checksum = crystalline_core::provision::receipt::sha256_hex(before.as_bytes());
    let edited = crystalline_core::manifest_template("platform", TODAY);

    engine
        .save_manifest("eng", &edited, &checksum, &Scope::Unrestricted, true)
        .await
        .unwrap();
    let question = saved(tmp.path()).domains["eng"]
        .rename_question
        .clone()
        .expect("the answer is recorded with the save");
    assert_eq!(question.from, "eng");
    assert_eq!(question.to, "platform");
    assert_eq!(question.answered, Some(RenameAnswer::Keep));

    sync_and_adopt(&engine).await;
    let cfg = saved(tmp.path());
    assert_eq!(cfg.domains["eng"].rename_question, Some(question));
    assert_eq!(engine.rename_question("eng"), None);
    assert_eq!(
        engine.local_domain_name("platform").await.as_deref(),
        Some("eng")
    );
}

/// A save without the keep records nothing itself: the adoption asks.
#[tokio::test]
async fn a_plain_save_of_a_new_name_leaves_the_question_to_the_adoption() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, root) = adopted_explicit_eng(tmp.path()).await;
    let before = std::fs::read_to_string(root.join("MANIFEST.md")).unwrap();
    let checksum = crystalline_core::provision::receipt::sha256_hex(before.as_bytes());
    let edited = crystalline_core::manifest_template("platform", TODAY);

    engine
        .save_manifest("eng", &edited, &checksum, &Scope::Unrestricted, false)
        .await
        .unwrap();
    assert_eq!(saved(tmp.path()).domains["eng"].rename_question, None);
    sync_and_adopt(&engine).await;
    assert!(engine.rename_question("eng").is_some());
}

/// Answering a question forgets who was told about it: a session told about
/// one question is told again about the next one on the same domain.
#[tokio::test]
async fn an_answered_question_is_told_again_when_a_new_one_comes() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, root) = adopted_explicit_eng(tmp.path()).await;
    declare(&root, "platform");
    sync_and_adopt(&engine).await;
    let scope = Scope::Unrestricted;
    assert!(
        engine
            .rename_guidance_once("s", "eng", &scope)
            .await
            .is_some()
    );
    assert!(
        engine
            .rename_guidance_once("s", "eng", &scope)
            .await
            .is_none()
    );

    engine.keep_manifest_rename("eng", &scope).await.unwrap();
    assert!(
        engine
            .rename_guidance_once("s", "eng", &scope)
            .await
            .is_none()
    );
    declare(&root, "core");
    sync_and_adopt(&engine).await;
    let line = engine
        .rename_guidance_once("s", "eng", &scope)
        .await
        .expect("the new question is told in the same session");
    assert!(line.contains("to core"), "{line}");
}

/// What `domain`'s engram `permalink` holds as stored.
async fn stored_content(engine: &Engine, domain: &str, permalink: &str) -> String {
    read(engine, domain, permalink).await["content"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A MANIFEST write that changes an explicit domain's `domain_name` asks the
/// rename question in that same write, with no sync and no adoption after
/// it, so no later write respells the old name before the question exists.
#[tokio::test]
async fn a_manifest_write_that_renames_asks_in_the_same_write() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, _root) = adopted_explicit_eng(tmp.path()).await;

    engine
        .edit_engram(&replace_manifest_name("eng", "eng", "platform"))
        .await
        .unwrap();
    let question = engine
        .rename_question("eng")
        .expect("the write asked the question");
    assert_eq!(
        (question.from.as_str(), question.to.as_str()),
        ("eng", "platform")
    );

    engine
        .write_engram(&write_params("eng", "Later", "See [[eng:note]]."))
        .await
        .unwrap();
    let later = stored_content(&engine, "eng", "later").await;
    assert!(later.contains("See [[eng:note]]."), "{later}");
}

/// The same for a virtual domain's MANIFEST engram.
#[tokio::test]
async fn a_virtual_manifest_write_that_renames_asks_in_the_same_write() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = adopting_engine(
        memory_store().await,
        tmp.path(),
        vec![(
            "scratch",
            DomainEntry::virtual_domain().with_name_origin(NameOrigin::Explicit),
        )],
    );
    engine.domain_add_virtual("scratch").await.unwrap();
    sync_and_adopt(&engine).await;
    assert_eq!(
        saved(tmp.path()).domains["scratch"]
            .canonical_seen
            .as_deref(),
        Some("scratch")
    );

    engine
        .edit_engram(&replace_manifest_name("scratch", "scratch", "notes"))
        .await
        .unwrap();
    let question = engine
        .rename_question("scratch")
        .expect("the write asked the question");
    assert_eq!(question.to, "notes");
}

/// A file domain whose MANIFEST changed on disk waits for the watch sync's
/// adoption to ask. Until then a write keeps the old name as written too.
#[tokio::test]
async fn a_name_changed_on_disk_is_held_until_the_adoption_asks() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, root) = adopted_explicit_eng(tmp.path()).await;
    declare(&root, "platform");
    engine.sync(None).await.unwrap();
    assert_eq!(engine.rename_question("eng"), None, "not adopted yet");

    engine
        .write_engram(&write_params("eng", "Meanwhile", "See [[eng:note]]."))
        .await
        .unwrap();
    let meanwhile = stored_content(&engine, "eng", "meanwhile").await;
    assert!(meanwhile.contains("See [[eng:note]]."), "{meanwhile}");
}

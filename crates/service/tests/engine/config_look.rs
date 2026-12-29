//! The daemon's look at its config file: a domain another process adds to the
//! file is taken in and synced without being named here, and nothing else
//! about the file changes the running engine.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crystalline_core::config::{self, DomainEntry, GlobalConfig, NameOrigin};
use crystalline_index::{Store, StoreLock, TursoStore};
use crystalline_service::Scope;
use crystalline_service::engine::{
    ConfigLook, ConfigureAction, Engine, RemovalStep, RenameStep, WatchEvent,
};
use crystalline_service::params::{ListDomainsParams, SearchParams};
use tokio::sync::mpsc::UnboundedReceiver;

/// Longer than any step of these tests takes on a loaded machine.
const LIMIT: Duration = Duration::from_secs(60);

fn folder(dir: &Path, name: &str) -> PathBuf {
    let root = dir.join(name);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("MANIFEST.md"),
        crystalline_core::manifest_template(name, "2026-01-01"),
    )
    .unwrap();
    std::fs::write(
        root.join("note.md"),
        format!(
            "---\ntype: engram\ntitle: Note\npermalink: note\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Note\n\nThe turbine of {name}.\n"
        ),
    )
    .unwrap();
    root
}

/// An engine as the daemon has it: started with `eng`, wired to a watcher's
/// channel, and the look that goes with it.
struct Fixture {
    tmp: tempfile::TempDir,
    engine: Arc<Engine>,
    look: ConfigLook,
    watched: UnboundedReceiver<WatchEvent>,
}

impl Fixture {
    async fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = GlobalConfig::default();
        cfg.domains.insert(
            "eng".to_string(),
            DomainEntry::file(folder(tmp.path(), "eng")),
        );
        let path = tmp.path().join("config.yaml");
        config::save_yaml(&path, &cfg).unwrap();
        let store: Arc<StoreLock<dyn Store>> =
            Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
        let (tx, watched) = tokio::sync::mpsc::unbounded_channel();
        let engine = Engine::new(store, cfg, None, Some(path))
            .with_state_dir(tmp.path().join("state"))
            .with_watch_channel(tx);
        engine.sync(None).await.unwrap();
        // Records `canonical_seen`, so no later adoption writes the file.
        engine.adopt_domain_names().await.unwrap();
        let look = engine.start_config_look();
        Fixture {
            tmp,
            engine: Arc::new(engine),
            look,
            watched,
        }
    }

    fn path(&self) -> PathBuf {
        self.tmp.path().join("config.yaml")
    }

    /// Change the config file as another process does.
    fn edit(&self, change: impl FnOnce(&mut GlobalConfig)) {
        let mut cfg: GlobalConfig = config::load_yaml(&self.path()).unwrap();
        change(&mut cfg);
        config::save_yaml(&self.path(), &cfg).unwrap();
    }

    fn add_file_domain(&self, name: &str, root: &Path) {
        let entry = DomainEntry::file(root).with_name_origin(NameOrigin::Explicit);
        self.edit(|cfg| {
            cfg.domains.insert(name.to_string(), entry);
        });
    }

    async fn look(&mut self) -> Vec<String> {
        self.engine.look_at_config(&mut self.look).await
    }

    async fn listed(&self) -> Vec<String> {
        let listing = self
            .engine
            .list_domains(&ListDomainsParams::default(), &Scope::Unrestricted)
            .await
            .unwrap();
        names(&listing["domains"], |d| d["name"].as_str())
    }

    /// What ctl `status` calls registered.
    async fn registered(&self) -> Vec<String> {
        let status = self.engine.status_report().await.unwrap();
        names(&status["registered"], |name| name.as_str())
    }

    /// The domains a search that names none finds the turbine in.
    async fn found(&self) -> Vec<String> {
        let hits = self
            .engine
            .search_engrams(
                &SearchParams {
                    query: Some("turbine".to_string()),
                    search_type: Some("text".to_string()),
                    ..SearchParams::default()
                },
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        names(&hits["hits"], |hit| hit["domain"].as_str())
    }

    /// The engrams a search for `word` finds, as `domain/permalink`.
    async fn hits(&self, word: &str) -> Vec<String> {
        let hits = self
            .engine
            .search_engrams(
                &SearchParams {
                    query: Some(word.to_string()),
                    search_type: Some("text".to_string()),
                    ..SearchParams::default()
                },
                &Scope::Unrestricted,
            )
            .await
            .unwrap();
        let mut found: Vec<String> = hits["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                format!(
                    "{}/{}",
                    h["domain"].as_str().unwrap(),
                    h["permalink"].as_str().unwrap()
                )
            })
            .collect();
        found.sort();
        found
    }

    /// The folders the watcher was told to add since the last call.
    fn added_roots(&mut self) -> Vec<PathBuf> {
        let mut added = Vec::new();
        while let Ok(event) = self.watched.try_recv() {
            if let WatchEvent::Add(_, root) = event {
                added.push(root);
            }
        }
        added
    }

    /// Another folder for the domain `name`, whose one engram is `fresh` with
    /// the word `lantern` in it.
    fn other_folder(&self, name: &str) -> PathBuf {
        let root = folder(&self.tmp.path().join("other"), name);
        std::fs::remove_file(root.join("note.md")).unwrap();
        std::fs::write(
            root.join("fresh.md"),
            "---\ntype: engram\ntitle: Fresh\npermalink: fresh\ntags:\n  - t\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# Fresh\n\nThe lantern.\n",
        )
        .unwrap();
        root
    }

    /// `name` is served from its new folder `root`, and nothing of the old
    /// one is left.
    async fn assert_served_anew(&mut self, name: &str, root: &Path) {
        assert!(self.registered().await.contains(&name.to_string()));
        assert_eq!(self.hits("lantern").await, [format!("{name}/fresh")]);
        assert!(
            !self.hits("turbine").await.contains(&format!("{name}/note")),
            "the engram of the old folder is gone"
        );
        assert_eq!(self.added_roots(), [root], "one add, with the new folder");
        assert_eq!(self.look().await, Vec::<String>::new());
        assert_eq!(self.added_roots(), Vec::<PathBuf>::new());
    }

    /// The names the watcher was told to add since the last call.
    fn added(&mut self) -> Vec<String> {
        let mut added = Vec::new();
        while let Ok(event) = self.watched.try_recv() {
            if let WatchEvent::Add(name, _) = event {
                added.push(name);
            }
        }
        added
    }
}

fn names(
    rows: &serde_json::Value,
    name: impl Fn(&serde_json::Value) -> Option<&str>,
) -> Vec<String> {
    let mut names: Vec<String> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| name(row).unwrap().to_string())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_domain_added_to_the_file_is_listed_and_found_without_naming_it() {
    let mut f = Fixture::new().await;
    assert_eq!(f.look().await, Vec::<String>::new(), "nothing is new yet");
    assert_eq!(f.added(), Vec::<String>::new());

    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    assert_eq!(f.look().await, ["notes"]);
    assert_eq!(f.listed().await, ["eng", "notes"]);
    assert_eq!(f.registered().await, ["eng", "notes"]);
    assert_eq!(f.found().await, ["eng", "notes"]);
    assert_eq!(f.added(), ["notes"], "the watcher hears of it once");

    assert_eq!(f.look().await, Vec::<String>::new());
    assert_eq!(f.added(), Vec::<String>::new(), "and not on every look");
}

#[tokio::test]
async fn a_virtual_domain_added_to_the_file_is_registered_and_not_watched() {
    let mut f = Fixture::new().await;
    f.edit(|cfg| {
        cfg.domains
            .insert("ideas".to_string(), DomainEntry::virtual_domain());
    });
    assert_eq!(f.look().await, ["ideas"]);
    assert_eq!(f.listed().await, ["eng", "ideas"]);
    assert_eq!(f.registered().await, ["eng", "ideas"]);
    assert_eq!(f.added(), Vec::<String>::new(), "it has no folder");
}

/// An entry that names no folder and is not virtual has nothing to serve.
#[tokio::test]
async fn an_entry_without_a_folder_is_left_alone() {
    let mut f = Fixture::new().await;
    f.edit(|cfg| {
        cfg.domains
            .insert("odd".to_string(), DomainEntry::default());
    });
    assert_eq!(f.look().await, Vec::<String>::new());
    assert_eq!(f.registered().await, ["eng"]);
}

/// Another text of the same size and time is not read: the look costs one
/// stat while the file does not change.
#[tokio::test]
async fn an_unchanged_file_is_not_read_again() {
    let mut f = Fixture::new().await;
    let root = folder(f.tmp.path(), "notes");
    f.add_file_domain("notes", &root);
    let with = std::fs::read(f.path()).unwrap();
    // The same file with the new domain in a comment.
    let text = String::from_utf8(with.clone()).unwrap();
    let at = text.find("  notes:").unwrap();
    let without = format!("{}{}", &text[..at], "#".repeat(text.len() - at));
    std::fs::write(f.path(), &without).unwrap();
    let time = std::fs::metadata(f.path()).unwrap().modified().unwrap();
    assert_eq!(f.look().await, Vec::<String>::new());

    let set_time = |time| {
        let file = std::fs::File::options()
            .write(true)
            .open(f.tmp.path().join("config.yaml"))
            .unwrap();
        file.set_modified(time).unwrap();
    };
    std::fs::write(f.path(), &with).unwrap();
    set_time(time);
    assert_eq!(
        f.engine.look_at_config(&mut f.look).await,
        Vec::<String>::new()
    );
    set_time(time + Duration::from_secs(2));
    assert_eq!(f.engine.look_at_config(&mut f.look).await, ["notes"]);
}

/// A broken file and a missing one change nothing, and no domain looks new
/// when the file is back: an editor may save by delete and create.
#[tokio::test]
async fn a_broken_or_missing_file_changes_nothing() {
    let mut f = Fixture::new().await;
    f.look().await;
    let good = std::fs::read(f.path()).unwrap();

    std::fs::write(f.path(), "domains: [unclosed\n").unwrap();
    assert_eq!(f.look().await, Vec::<String>::new());
    assert_eq!(f.registered().await, ["eng"]);

    std::fs::remove_file(f.path()).unwrap();
    assert_eq!(f.look().await, Vec::<String>::new());
    assert_eq!(f.registered().await, ["eng"]);

    std::fs::write(f.path(), good).unwrap();
    assert_eq!(f.look().await, Vec::<String>::new());
    assert_eq!(f.added(), Vec::<String>::new(), "eng is not new");

    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    assert_eq!(f.look().await, ["notes"], "the good file works again");
}

/// In document mode the database holds the domains. A config file on disk is
/// only the read-only base of the start.
#[tokio::test]
async fn in_document_mode_the_file_is_not_looked_at() {
    use crystalline_engine::persisted::{MemoryDocument, PersistedConfig};
    let f = Fixture::new().await;
    let store: Arc<StoreLock<dyn Store>> =
        Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap()));
    let base: GlobalConfig = config::load_yaml(&f.path()).unwrap();
    let engine = Arc::new(
        Engine::new(store, GlobalConfig::default(), None, Some(f.path()))
            .with_state_dir(f.tmp.path().join("other-state"))
            .with_persisted(
                PersistedConfig::Document {
                    doc: Arc::new(MemoryDocument::default()),
                    base: Some(f.path()),
                },
                Some(base),
            )
            .unwrap(),
    );
    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    let mut look = ConfigLook::new(["eng".to_string()]);
    assert_eq!(engine.look_at_config(&mut look).await, Vec::<String>::new());
    let status = engine.status_report().await.unwrap();
    assert_eq!(status["registered"], serde_json::json!(["eng"]));
}

/// A domain whose folder is not there yet (a disk that is not mounted, a
/// clone that still runs) is not taken in. One warning stands for many looks.
#[tokio::test]
async fn a_missing_folder_warns_once_and_is_taken_in_when_it_appears() {
    let (logs, _guard) = crate::support::capture_logs();
    let mut f = Fixture::new().await;
    f.add_file_domain("notes", &f.tmp.path().join("notes"));
    for _ in 0..5 {
        assert_eq!(f.look().await, Vec::<String>::new());
    }
    let warned = |logs: &crate::support::CapturedLogs| {
        logs.lines()
            .into_iter()
            .filter(|line| line.starts_with("WARN") && line.contains("domain folder"))
            .collect::<Vec<_>>()
    };
    let lines = warned(&logs);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("domain folder failing")
            && lines[0].contains("notes")
            && lines[0].contains("does not exist"),
        "{lines:?}"
    );
    assert_eq!(f.registered().await, ["eng"]);
    assert_eq!(f.added(), Vec::<String>::new());

    folder(f.tmp.path(), "notes");
    assert_eq!(f.look().await, ["notes"]);
    assert_eq!(f.added(), ["notes"]);
    assert_eq!(warned(&logs).len(), 1);
    assert!(logs.any_contains("domain folder recovered"));
}

/// A sync that fails is tried again on the next look. The watcher hears of
/// the domain at the take-in and once more when the sync worked, not on
/// every look between.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_sync_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new().await;
    let root = folder(f.tmp.path(), "notes");
    f.add_file_domain("notes", &root);
    let mode = |mode| {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o000);
    if std::fs::read_dir(&root).is_ok() {
        return; // root reads it anyway
    }
    let looks = [f.look().await, f.look().await, f.look().await];
    mode(0o755);
    assert_eq!(looks, [const { Vec::<String>::new() }; 3]);
    assert_eq!(f.added(), ["notes"]);

    assert_eq!(f.look().await, ["notes"]);
    assert_eq!(f.found().await, ["eng", "notes"]);
    assert_eq!(f.added(), ["notes"]);
}

/// A settings change of the daemon reads the whole file, so a domain another
/// process added comes into memory with it. Nobody synced or watched it, so
/// the look still does.
#[tokio::test]
async fn a_domain_a_settings_change_brought_along_is_still_synced() {
    let mut f = Fixture::new().await;
    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    f.engine
        .configure(&ConfigureAction::Set {
            key: "service.response_format".into(),
            value: "json".into(),
        })
        .await
        .unwrap();
    assert!(f.engine.config().domains.contains_key("notes"));
    assert_eq!(f.found().await, ["eng"], "in memory and not synced");

    assert_eq!(f.look().await, ["notes"]);
    assert_eq!(f.found().await, ["eng", "notes"]);
    assert_eq!(f.registered().await, ["eng", "notes"], "named once");
    assert_eq!(f.added(), ["notes"]);
}

/// Kept texts of an earlier domain of the name are set aside before the new
/// one is served, and those of a domain that is served already stay.
#[tokio::test]
async fn only_a_domain_nobody_served_gives_up_its_kept_texts() {
    let mut f = Fixture::new().await;
    let kept = |name: &str| f.tmp.path().join("state/kept").join(name);
    let (old, own) = (kept("notes"), kept("ideas"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("a.md"), "of an earlier domain").unwrap();
    for name in ["notes", "ideas"] {
        f.add_file_domain(name, &folder(f.tmp.path(), name));
    }
    // A lookup by name serves `ideas` before the look comes round, and a
    // room keeps a text of it.
    f.engine.sync(Some("ideas")).await.unwrap();
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("b.md"), "its own").unwrap();

    let mut served = f.look().await;
    served.sort();
    assert_eq!(served, ["ideas", "notes"]);
    assert!(!old.exists(), "the text of the earlier domain is set aside");
    assert!(own.join("b.md").is_file(), "its own text stays");
}

/// A domain is removed between the checks of a look and its take-in: it
/// stays gone.
#[tokio::test]
async fn a_removal_during_a_look_wins() {
    let mut f = Fixture::new().await;
    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    let hold = f.engine.hold_next_take_in();
    let looking = {
        let engine = f.engine.clone();
        let mut look = std::mem::replace(&mut f.look, ConfigLook::new([]));
        tokio::spawn(async move {
            let served = engine.look_at_config(&mut look).await;
            (served, look)
        })
    };
    tokio::time::timeout(LIMIT, hold.reached())
        .await
        .expect("the look reaches the take-in");
    f.engine.domain_remove("notes").await.unwrap();
    hold.release();
    let (served, look) = looking.await.unwrap();
    f.look = look;

    assert_eq!(served, Vec::<String>::new());
    assert_eq!(f.look().await, Vec::<String>::new());
    assert_eq!(f.registered().await, ["eng"]);
    assert_eq!(f.listed().await, ["eng"]);
    assert_eq!(f.found().await, ["eng"]);
    assert_eq!(f.added(), Vec::<String>::new());
}

/// A domain is removed while the look still syncs it, after its folder was
/// read: nothing of it stays, and the look says nothing about its folder.
#[tokio::test]
async fn a_removal_during_the_sync_of_a_look_wins() {
    let (logs, _guard) = crate::support::capture_logs();
    let mut f = Fixture::new().await;
    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    let (entered, release) = f.engine.hold_next_apply_until();
    let looking = {
        let engine = f.engine.clone();
        let mut look = std::mem::replace(&mut f.look, ConfigLook::new([]));
        tokio::spawn(async move {
            engine.look_at_config(&mut look).await;
            look
        })
    };
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .expect("the sync reaches its apply");
    f.engine.domain_remove("notes").await.unwrap();
    release.notify_one();
    f.look = looking.await.unwrap();

    assert_eq!(f.look().await, Vec::<String>::new());
    assert_eq!(f.registered().await, ["eng"]);
    assert_eq!(f.listed().await, ["eng"]);
    assert_eq!(f.found().await, ["eng"]);
    let row = f.engine.store().lock().await.domain_id("notes").await;
    assert_eq!(row.unwrap(), None, "no index row is left");
    assert!(!logs.any_contains("domain folder"), "{:?}", logs.lines());
}

/// While a rename runs the look leaves both names alone. Afterwards the new
/// name is synced, and the old one is gone.
#[tokio::test]
async fn a_look_during_a_rename_waits_for_it() {
    let mut f = Fixture::new().await;
    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    let hold = f.engine.hold_rename_after(RenameStep::IndexRow);
    f.engine.sync(Some("notes")).await.unwrap();
    f.added();
    let renaming = {
        let engine = f.engine.clone();
        tokio::spawn(async move {
            engine
                .rename_domain_local(
                    "notes",
                    "journal",
                    NameOrigin::Explicit,
                    &Scope::Unrestricted,
                )
                .await
        })
    };
    tokio::time::timeout(LIMIT, hold.reached())
        .await
        .expect("the rename reaches its hold");
    assert_eq!(f.look().await, Vec::<String>::new());
    assert_eq!(f.added(), Vec::<String>::new());
    hold.release();
    renaming.await.unwrap().unwrap();

    f.look().await;
    assert_eq!(f.registered().await, ["eng", "journal"]);
    assert_eq!(f.found().await, ["eng", "journal"]);
}

/// A domain is removed and added again with another folder before the next
/// look: for the look the file held the name all the time.
#[tokio::test]
async fn a_domain_removed_and_added_again_between_two_looks_is_served() {
    for from_start in [true, false] {
        let mut f = Fixture::new().await;
        let name = if from_start { "eng" } else { "notes" };
        if !from_start {
            f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
        }
        f.look().await;
        f.added_roots();

        f.engine.domain_remove(name).await.unwrap();
        let root = f.other_folder(name);
        f.add_file_domain(name, &root);
        assert_eq!(f.look().await, [name]);
        f.assert_served_anew(name, &root).await;
    }
}

/// The name comes back between the save of a removal and the engine's
/// forgetting, and a look runs in between.
#[tokio::test]
async fn a_name_that_comes_back_inside_a_removal_is_served_after_it() {
    for step in [RemovalStep::Saved, RemovalStep::Forgotten] {
        let mut f = Fixture::new().await;
        f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
        assert_eq!(f.look().await, ["notes"]);

        let hold = f.engine.hold_removal_after(step);
        let removing = {
            let engine = f.engine.clone();
            tokio::spawn(async move { engine.domain_remove("notes").await })
        };
        tokio::time::timeout(LIMIT, hold.reached())
            .await
            .expect("the removal reaches its hold");
        let root = f.other_folder("notes");
        f.add_file_domain("notes", &root);
        f.look().await;
        hold.release();
        removing.await.unwrap().unwrap();
        // The adds of a look inside the removal are not what counts.
        f.added_roots();

        assert_eq!(f.look().await, ["notes"], "{step:?}");
        f.assert_served_anew("notes", &root).await;
    }
}

/// The caller of a removal goes away after the index rows are cleared. The
/// name came back meanwhile and its new rows went with the old ones, so the
/// next look has to serve it anew.
#[tokio::test]
async fn a_name_that_comes_back_inside_a_dropped_removal_is_served_after_it() {
    let mut f = Fixture::new().await;
    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    assert_eq!(f.look().await, ["notes"]);

    let forgotten = f.engine.hold_removal_after(RemovalStep::Forgotten);
    let removing = {
        let engine = f.engine.clone();
        tokio::spawn(async move { engine.domain_remove("notes").await })
    };
    tokio::time::timeout(LIMIT, forgotten.reached())
        .await
        .expect("the removal forgets the domain");
    let root = f.other_folder("notes");
    f.add_file_domain("notes", &root);
    assert_eq!(f.look().await, ["notes"]);
    f.added_roots();
    let cleared = f.engine.hold_removal_after(RemovalStep::Cleared);
    forgotten.release();
    tokio::time::timeout(LIMIT, cleared.reached())
        .await
        .expect("the removal clears the rows");
    removing.abort();
    assert!(removing.await.unwrap_err().is_cancelled());

    assert_eq!(f.look().await, ["notes"]);
    f.assert_served_anew("notes", &root).await;
}

/// The same while a long look still syncs the domain: its end must not hide
/// the removal from the next look.
#[tokio::test]
async fn a_domain_removed_and_added_again_while_a_look_syncs_it_is_served() {
    let mut f = Fixture::new().await;
    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    let (entered, release) = f.engine.hold_next_apply_until();
    let looking = {
        let engine = f.engine.clone();
        let mut look = std::mem::replace(&mut f.look, ConfigLook::new([]));
        tokio::spawn(async move {
            engine.look_at_config(&mut look).await;
            look
        })
    };
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .expect("the sync reaches its apply");
    f.engine.domain_remove("notes").await.unwrap();
    let root = f.other_folder("notes");
    f.add_file_domain("notes", &root);
    release.notify_one();
    f.look = looking.await.unwrap();
    f.added_roots();

    assert_eq!(f.look().await, ["notes"]);
    f.assert_served_anew("notes", &root).await;
}

/// A look that hears of the removal and cannot read the file does not lose
/// the name, and a removal with nothing added brings nothing back.
#[tokio::test]
async fn a_removal_is_remembered_over_a_broken_file() {
    let mut f = Fixture::new().await;
    f.look().await;
    f.engine.domain_remove("eng").await.unwrap();
    let good = std::fs::read(f.path()).unwrap();
    std::fs::write(f.path(), "domains: [unclosed\n").unwrap();
    assert_eq!(f.look().await, Vec::<String>::new());

    std::fs::write(f.path(), good).unwrap();
    let root = f.other_folder("eng");
    f.add_file_domain("eng", &root);
    assert_eq!(f.look().await, ["eng"]);
    f.assert_served_anew("eng", &root).await;

    f.engine.domain_remove("eng").await.unwrap();
    for _ in 0..2 {
        assert_eq!(f.look().await, Vec::<String>::new());
    }
    assert_eq!(f.registered().await, Vec::<String>::new());
    assert_eq!(f.added_roots(), Vec::<PathBuf>::new());
}

/// A rename frees its old name as a removal does.
#[tokio::test]
async fn the_old_name_of_a_rename_can_be_added_again_at_once() {
    let mut f = Fixture::new().await;
    f.look().await;
    f.engine
        .rename_domain_local(
            "eng",
            "machines",
            NameOrigin::Explicit,
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let root = f.other_folder("eng");
    f.add_file_domain("eng", &root);
    assert!(f.look().await.contains(&"eng".to_string()));
    assert_eq!(f.registered().await, ["eng", "machines"]);
    assert_eq!(f.hits("lantern").await, ["eng/fresh"]);
    assert_eq!(f.hits("turbine").await, ["machines/note"]);
}

/// A sync that works after a failed one settles the domain only when the
/// file still holds it readable: the watcher has to hear of it.
#[cfg(unix)]
#[tokio::test]
async fn a_repeated_sync_settles_only_when_the_file_can_be_read() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fixture::new().await;
    let root = folder(f.tmp.path(), "notes");
    f.add_file_domain("notes", &root);
    let good = std::fs::read(f.path()).unwrap();
    let mode = |mode| {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o000);
    if std::fs::read_dir(&root).is_ok() {
        return; // root reads it anyway
    }
    f.look().await;
    mode(0o755);
    assert_eq!(f.added(), ["notes"]);

    let (entered, release) = f.engine.hold_next_apply_until();
    let looking = {
        let engine = f.engine.clone();
        let mut look = std::mem::replace(&mut f.look, ConfigLook::new([]));
        tokio::spawn(async move {
            let served = engine.look_at_config(&mut look).await;
            (served, look)
        })
    };
    tokio::time::timeout(LIMIT, entered.notified())
        .await
        .expect("the sync reaches its apply");
    std::fs::write(f.path(), "domains: [unclosed\n").unwrap();
    release.notify_one();
    let (served, look) = looking.await.unwrap();
    f.look = look;
    assert_eq!(served, Vec::<String>::new());
    assert_eq!(f.added(), Vec::<String>::new());

    std::fs::write(f.path(), good).unwrap();
    assert_eq!(f.look().await, ["notes"]);
    assert_eq!(f.added(), ["notes"], "the watcher hears of it");
}

/// A folder that hangs holds up no other new domain, and its check is not
/// started again while the first one still hangs.
#[tokio::test]
async fn a_folder_that_hangs_holds_up_no_other_domain() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    /// Frees the hanging check however the test ends.
    struct Free(Arc<AtomicBool>);
    impl Drop for Free {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let (logs, _guard) = crate::support::capture_logs();
    let mut f = Fixture::new().await;
    let slow = folder(f.tmp.path(), "away");
    f.add_file_domain("away", &slow);
    f.add_file_domain("notes", &folder(f.tmp.path(), "notes"));
    let free = Free(Arc::new(AtomicBool::new(false)));
    let started = Arc::new(AtomicUsize::new(0));
    let (answers, count) = (free.0.clone(), started.clone());
    f.look
        .check_folders_with(Duration::from_secs(2), move |root| {
            if root == slow {
                count.fetch_add(1, Ordering::SeqCst);
                while !answers.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            None
        });
    let served = tokio::time::timeout(LIMIT, f.look())
        .await
        .expect("a hanging folder ends no look");
    assert_eq!(served, ["notes"]);
    for _ in 0..3 {
        assert_eq!(f.look().await, Vec::<String>::new());
    }
    assert_eq!(
        started.load(Ordering::SeqCst),
        1,
        "one check for the folder"
    );
    let warned: Vec<String> = logs
        .lines()
        .into_iter()
        .filter(|line| line.starts_with("WARN") && line.contains("domain folder"))
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("did not answer"), "{warned:?}");

    free.0.store(true, Ordering::SeqCst);
    let deadline = std::time::Instant::now() + LIMIT;
    while f.look().await != ["away"] {
        assert!(
            std::time::Instant::now() < deadline,
            "it is served in the end"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A folder that always answers, but never in time, is served by a later look
/// with the answer that came late.
#[tokio::test]
async fn a_folder_that_always_answers_late_is_served() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut f = Fixture::new().await;
    f.add_file_domain("far", &folder(f.tmp.path(), "far"));
    let started = Arc::new(AtomicUsize::new(0));
    let (answer, answers) = std::sync::mpsc::channel::<()>();
    let (count, answers) = (started.clone(), std::sync::Mutex::new(answers));
    f.look
        .check_folders_with(Duration::from_millis(50), move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            // Ends with an error when the test drops its sender.
            let _ = answers.lock().unwrap().recv();
            None
        });
    assert_eq!(f.look().await, Vec::<String>::new());

    // One answer, for the check that runs. A second check would be late again.
    answer.send(()).unwrap();
    let deadline = std::time::Instant::now() + LIMIT;
    while f.look().await != ["far"] {
        assert_eq!(
            started.load(Ordering::SeqCst),
            1,
            "the late answer is used, not asked for again"
        );
        assert!(std::time::Instant::now() < deadline, "it is never served");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(started.load(Ordering::SeqCst), 1);
    assert_eq!(f.registered().await, ["eng", "far"]);
}

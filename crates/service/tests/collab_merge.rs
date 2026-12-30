//! External changes: an agent, git or the CLI writes the file while a session
//! holds it open. A clean three-way merge flows into the live room; a genuine
//! collision suspends saving until the room resolves it; a deleted file is its
//! own conflict kind. Driven without sockets and without sleeping, like
//! collab_saves.rs.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use crystalline_core::config::{
    DomainEntry, GlobalConfig, OriginConfig, ResponseFormat, ServiceConfig,
};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::collab::control::{self, Control};
use crystalline_service::collab::session::{CollabSessions, Frame, IDLE_CHECK_MS, Joined};
use yrs::sync::{Message, MessageReader, SyncMessage};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, Options, ReadTxn, Text, Transact, Update};

const ALPHA: &str = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Alpha\n\nA rule about alpha.\n";

/// A file domain `eng` holding MANIFEST and alpha, synced into an in-memory
/// store. Mirrors `collab_saves.rs::engine_fixture`; integration test crates
/// share no helpers, so it is copied rather than imported.
async fn engine_fixture() -> (tempfile::TempDir, Arc<Engine>, support::ScratchStateDir) {
    engine_fixture_with(|_| {}).await
}

/// [`engine_fixture`] with `change` made to the config before it is read.
/// The records of the domains' origins are in `origins/`.
async fn engine_fixture_with(
    change: impl FnOnce(&mut GlobalConfig),
) -> (tempfile::TempDir, Arc<Engine>, support::ScratchStateDir) {
    let scratch = support::ScratchStateDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();
    let dir = root.join("eng");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n",
    )
    .unwrap();
    std::fs::write(dir.join("alpha.md"), ALPHA).unwrap();
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(dir));
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    change(&mut cfg);
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(
        Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg,
            None,
            Some(config_path),
        )
        .with_origins_dir(root.join("origins")),
    );
    engine.sync(None).await.unwrap();
    (tmp, engine, scratch)
}

/// Frame one client update the way the provider sends it.
fn frame_update(update: Vec<u8>) -> Vec<u8> {
    Message::Sync(SyncMessage::Update(update)).encode_v1()
}

/// Split a greeting/reply buffer into its protocol messages.
fn messages_of(bytes: &[u8]) -> Vec<Message> {
    let mut decoder = DecoderV1::from(bytes);
    MessageReader::new(&mut decoder)
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A JS-shaped client doc, synced against the session.
async fn sync_client(joined: &Joined) -> Doc {
    let doc = Doc::with_options(Options {
        offset_kind: yrs::OffsetKind::Utf16,
        ..Options::default()
    });
    let sv = doc.transact().state_vector();
    let replies = joined
        .session
        .handle_frame(
            joined.conn,
            &Message::Sync(SyncMessage::SyncStep1(sv)).encode_v1(),
        )
        .await;
    let Message::Sync(SyncMessage::SyncStep2(update)) = &messages_of(&replies[0])[0] else {
        panic!("step1 is answered with step2");
    };
    doc.transact_mut()
        .apply_update(Update::decode_v1(update).unwrap())
        .unwrap();
    doc
}

/// Append `line` plus a newline at the DOCUMENT END and send it.
async fn append_line(joined: &Joined, doc: &Doc, line: &str) {
    let text = doc.get_or_insert_text("content");
    let update = {
        let mut txn = doc.transact_mut();
        let end = text.get_string(&txn).encode_utf16().count() as u32;
        text.insert(&mut txn, end, &format!("{line}\n"));
        txn.encode_update_v1()
    };
    joined
        .session
        .handle_frame(joined.conn, &frame_update(update))
        .await;
}

/// Clear the text and refill it with `content`, in one transaction.
async fn replace_all(joined: &Joined, doc: &Doc, content: &str) {
    let text = doc.get_or_insert_text("content");
    let update = {
        let mut txn = doc.transact_mut();
        let len = text.get_string(&txn).encode_utf16().count() as u32;
        text.remove_range(&mut txn, 0, len);
        text.insert(&mut txn, 0, content);
        txn.encode_update_v1()
    };
    joined
        .session
        .handle_frame(joined.conn, &frame_update(update))
        .await;
}

/// The control in this frame, if it carries one.
fn control_of(frame: &Frame) -> Option<Control> {
    let mut decoder = DecoderV1::from(frame.bytes.as_ref());
    MessageReader::new(&mut decoder)
        .flatten()
        .find_map(|message| match message {
            Message::Custom(control::CONTROL_TAG, payload) => control::decode(&payload),
            _ => None,
        })
}

/// The next control on this receiver, skipping sync and awareness frames;
/// panics after ten seconds so a missing broadcast fails loudly.
async fn next_control(rx: &mut tokio::sync::broadcast::Receiver<Frame>) -> Control {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a control frame arrives in time")
            .expect("the broadcast channel stays open");
        let mut decoder = DecoderV1::from(frame.bytes.as_ref());
        for message in MessageReader::new(&mut decoder).flatten() {
            if let Message::Custom(control::CONTROL_TAG, payload) = message
                && let Some(found) = control::decode(&payload)
            {
                return found;
            }
        }
    }
}

/// [`next_control`], applying every document update that arrives ahead of it
/// to `doc`. What a real client does: a server-side merge reaches the editor
/// before the author's next keystroke, so the keystroke is composed against
/// the merged text rather than concurrently with it.
async fn next_control_syncing(
    rx: &mut tokio::sync::broadcast::Receiver<Frame>,
    doc: &Doc,
) -> Control {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a control frame arrives in time")
            .expect("the broadcast channel stays open");
        let mut decoder = DecoderV1::from(frame.bytes.as_ref());
        for message in MessageReader::new(&mut decoder).flatten() {
            match message {
                Message::Custom(control::CONTROL_TAG, payload) => {
                    if let Some(found) = control::decode(&payload) {
                        return found;
                    }
                }
                Message::Sync(SyncMessage::Update(update)) => {
                    if let Ok(decoded) = Update::decode_v1(&update) {
                        let _ = doc.transact_mut().apply_update(decoded);
                    }
                }
                _ => {}
            }
        }
    }
}

#[tokio::test]
async fn a_clean_external_edit_merges_into_the_room_and_the_file() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    // Mine: refine the heading. Theirs: an external append at the end,
    // written behind the session's back. The two hunks have the untouched
    // body line between them, so the three-way merge is clean (an edit that
    // TOUCHED the appended-to line would collide instead; see merge.rs).
    replace_all(&joined, &doc, &ALPHA.replace("# Alpha", "# Alpha, refined")).await;
    let path = tmp.path().join("eng/alpha.md");
    let external = std::fs::read_to_string(&path).unwrap() + "\ntheirs: appended line\n";
    std::fs::write(&path, &external).unwrap();

    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;

    // The room hears about the merge, then the save that landed it.
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Merged
    ));
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Saved { .. }
    ));
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains("# Alpha, refined"), "my edit survived");
    assert!(
        on_disk.contains("theirs: appended line"),
        "their edit survived"
    );
    // And the live doc converged onto the same text.
    let (file_now, dirty) = joined.session.snapshot().await;
    assert_eq!(file_now, on_disk);
    assert!(!dirty);
    // The row describes the bytes on disk, which a status after a restart
    // relies on instead of reading the file.
    let store = engine.store();
    let store = store.lock().await;
    let id = store.domain_id("eng").await.unwrap().unwrap();
    let row = store.file_stamps(id).await.unwrap()["alpha.md"].clone();
    assert_eq!(row.sha256, support::sha256_hex(on_disk.as_bytes()));
    assert_eq!(row.size, on_disk.len() as u64);
}

#[tokio::test]
async fn an_idle_session_pulls_external_edits_in_without_writing() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let _doc = sync_client(&joined).await;
    let path = tmp.path().join("eng/alpha.md");
    let external = std::fs::read_to_string(&path)
        .unwrap()
        .replace("A rule", "An external rule");
    std::fs::write(&path, &external).unwrap();
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();

    joined
        .session
        .tick_save(Instant::now() + Duration::from_millis(IDLE_CHECK_MS + 100))
        .await;

    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Merged
    ));
    let (file_now, dirty) = joined.session.snapshot().await;
    assert_eq!(file_now, external, "the room converged onto theirs");
    assert!(!dirty);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        before,
        "nothing was written back: the file already held this text"
    );
}

#[tokio::test]
async fn colliding_edits_suspend_saving_until_the_room_resolves_mine() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    let path = tmp.path().join("eng/alpha.md");
    // Both sides rewrite the same body line.
    replace_all(&joined, &doc, &ALPHA.replace("A rule about alpha.", "MINE")).await;
    std::fs::write(&path, ALPHA.replace("A rule about alpha.", "THEIRS")).unwrap();

    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let Control::Conflict {
        conflict_kind,
        theirs,
        ..
    } = next_control(&mut joined.rx).await
    else {
        panic!("the room is told");
    };
    assert_eq!(conflict_kind, "edit");
    assert!(theirs.unwrap().contains("THEIRS"));
    // Saving is suspended: further ticks write nothing.
    joined
        .session
        .tick_save(Instant::now() + Duration::from_secs(60))
        .await;
    assert!(std::fs::read_to_string(&path).unwrap().contains("THEIRS"));
    // And a flush gets no receipt, though it asks for one.
    let replies = joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    assert!(replies.is_empty());

    // The room picks mine: the session text lands over theirs.
    joined
        .session
        .handle_frame(
            joined.conn,
            &control::encode(&Control::Resolve {
                choice: "mine".into(),
            }),
        )
        .await;
    joined.session.tick_save(Instant::now()).await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Saved { .. }
    ));
    assert!(std::fs::read_to_string(&path).unwrap().contains("MINE"));
}

/// "Mine" with nothing left to write: somebody typed the room's text into
/// their version while the conflict stood, before the choice or right after
/// it. No save writes, so the receipt is the only word that the conflict is
/// over.
#[tokio::test]
async fn resolving_mine_with_nothing_to_write_still_says_the_conflict_is_over() {
    for typed_first in [true, false] {
        let (tmp, engine, _scratch) = engine_fixture().await;
        let sessions = CollabSessions::new(engine);
        let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
        let doc = sync_client(&joined).await;
        let path = tmp.path().join("eng/alpha.md");
        let theirs = ALPHA.replace("A rule about alpha.", "THEIRS");
        replace_all(&joined, &doc, &ALPHA.replace("A rule about alpha.", "MINE")).await;
        std::fs::write(&path, &theirs).unwrap();
        joined
            .session
            .handle_frame(joined.conn, &control::encode(&Control::Flush))
            .await;
        joined.session.tick_save(Instant::now()).await;
        assert!(matches!(
            next_control(&mut joined.rx).await,
            Control::Conflict { .. }
        ));
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();

        if typed_first {
            replace_all(&joined, &doc, &theirs).await;
        }
        joined
            .session
            .handle_frame(
                joined.conn,
                &control::encode(&Control::Resolve {
                    choice: "mine".into(),
                }),
            )
            .await;
        if !typed_first {
            replace_all(&joined, &doc, &theirs).await;
        }
        joined.session.tick_save(Instant::now()).await;
        assert!(
            matches!(next_control(&mut joined.rx).await, Control::Saved { .. }),
            "the room is told that the conflict is over"
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            before,
            "nothing was written"
        );
        // Said once: a later tick with nothing new stays quiet.
        sync_nothing(&joined).await;
        joined
            .session
            .tick_save(Instant::now() + Duration::from_secs(60))
            .await;
        while let Ok(frame) = joined.rx.try_recv() {
            assert!(
                !matches!(control_of(&frame), Some(Control::Saved { .. })),
                "no second receipt"
            );
        }
    }
}

#[tokio::test]
async fn resolving_theirs_replaces_the_live_text_and_touches_nothing() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    let path = tmp.path().join("eng/alpha.md");
    let theirs = ALPHA.replace("A rule about alpha.", "THEIRS");
    replace_all(&joined, &doc, &ALPHA.replace("A rule about alpha.", "MINE")).await;
    std::fs::write(&path, &theirs).unwrap();
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Conflict { .. }
    ));
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();

    joined
        .session
        .handle_frame(
            joined.conn,
            &control::encode(&Control::Resolve {
                choice: "theirs".into(),
            }),
        )
        .await;
    // The room hears the convergence; the live doc now holds theirs, and this
    // client adopts the same edit before it types again.
    assert!(matches!(
        next_control_syncing(&mut joined.rx, &doc).await,
        Control::Merged
    ));
    let (file_now, dirty) = joined.session.snapshot().await;
    assert_eq!(file_now, theirs);
    assert!(!dirty);
    // Nothing was written: the file already held this text, and saving is no
    // longer suspended.
    joined
        .session
        .tick_save(Instant::now() + Duration::from_secs(60))
        .await;
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        before
    );
    // A fresh edit afterward saves normally over the adopted checksum.
    append_line(&joined, &doc, "after the storm").await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Saved { .. }
    ));
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .ends_with("after the storm\n")
    );
}

#[tokio::test]
async fn an_external_delete_is_its_own_conflict_and_mine_restores_the_file() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &ALPHA.replace("A rule", "An unsaved rule")).await;
    std::fs::remove_file(tmp.path().join("eng/alpha.md")).unwrap();

    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let Control::Conflict {
        conflict_kind,
        theirs,
        ..
    } = next_control(&mut joined.rx).await
    else {
        panic!("deleted conflict");
    };
    assert_eq!(conflict_kind, "deleted");
    assert!(theirs.is_none());

    joined
        .session
        .handle_frame(
            joined.conn,
            &control::encode(&Control::Resolve {
                choice: "mine".into(),
            }),
        )
        .await;
    joined.session.tick_save(Instant::now()).await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Saved { .. }
    ));
    let restored = std::fs::read_to_string(tmp.path().join("eng/alpha.md")).unwrap();
    assert!(
        restored.contains("An unsaved rule"),
        "the session text came back"
    );
}

#[tokio::test]
async fn a_deleted_conflict_never_restores_over_a_file_that_came_back() {
    // "Deleted" means the engram is not there to SAVE, which an external
    // rename produces while the file itself sits on disk holding the other
    // author's work. A restore has no CAS to stop it, so the resolve reads the
    // path first: their bytes survive and the room is asked again.
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &ALPHA.replace("A rule", "An unsaved rule")).await;

    // The external author renames the engram whole and rewrites its body; the
    // reindex takes 'alpha' out of the index while alpha.md stays on disk.
    let path = tmp.path().join("eng/alpha.md");
    let external = ALPHA
        .replace("permalink: alpha", "permalink: beta")
        .replace("title: Alpha", "title: Beta")
        .replace("A rule about alpha.", "THEIR OWN WORK");
    std::fs::write(&path, &external).unwrap();
    engine.sync(None).await.unwrap();

    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let Control::Conflict { conflict_kind, .. } = next_control(&mut joined.rx).await else {
        panic!("the engram is gone from the index");
    };
    assert_eq!(conflict_kind, "deleted");

    joined
        .session
        .handle_frame(
            joined.conn,
            &control::encode(&Control::Resolve {
                choice: "mine".into(),
            }),
        )
        .await;
    let Control::Conflict {
        conflict_kind,
        theirs,
        ..
    } = next_control(&mut joined.rx).await
    else {
        panic!("the room is asked again, with their text in view");
    };
    assert_eq!(conflict_kind, "edit");
    assert!(theirs.unwrap().contains("THEIR OWN WORK"));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        external,
        "their bytes were never overwritten"
    );
    // And saving stays suspended rather than landing behind their back.
    joined
        .session
        .tick_save(Instant::now() + Duration::from_secs(60))
        .await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
}

/// An external write that mixes line endings is no longer the room's
/// decision: it merges as LF like any other edit. The room only read it, so
/// the file keeps the bytes it was written with until the next save.
///
/// This replaces a test that used a mixed theirs to raise a conflict with
/// nothing typed in the room. That shape cannot happen any more: a room that
/// typed nothing holds the base text, and a merge against an unchanged side
/// always takes the other side cleanly.
#[tokio::test]
async fn a_mixed_endings_external_edit_merges_into_the_room_as_lf() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let _doc = sync_client(&joined).await;
    let path = tmp.path().join("eng/alpha.md");
    let external = ALPHA
        .replace("A rule about alpha.", "THEIRS")
        .replacen("---\n", "---\r\n", 1);
    std::fs::write(&path, &external).unwrap();

    joined
        .session
        .tick_save(Instant::now() + Duration::from_millis(IDLE_CHECK_MS + 100))
        .await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Merged
    ));
    let (file_now, dirty) = joined.session.snapshot().await;
    assert_eq!(file_now, external.replace("\r\n", "\n"));
    assert!(!dirty, "their text is the room's base now");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        external,
        "a room that only read the file did not rewrite it"
    );
}

#[tokio::test]
async fn accepting_an_external_delete_closes_the_session() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &ALPHA.replace("A rule", "A doomed rule")).await;
    let path = tmp.path().join("eng/alpha.md");
    std::fs::remove_file(&path).unwrap();
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Conflict { .. }
    ));

    joined
        .session
        .handle_frame(
            joined.conn,
            &control::encode(&Control::Resolve {
                choice: "theirs".into(),
            }),
        )
        .await;
    let Control::Closed { reason, .. } = next_control(&mut joined.rx).await else {
        panic!("the room is told the session is over");
    };
    assert_eq!(reason, "deleted");
    // The deletion stands: no final save resurrects the file.
    assert!(joined.session.remove_conn(joined.conn).await);
    joined.session.final_save().await;
    sessions.dispose_if_empty(&joined.session).await;
    assert!(
        !path.exists(),
        "accepting the deletion never writes the file back"
    );
    assert_eq!(sessions.session_count().await, 0);
}

/// What a room reads when the disk refuses the server's write.
#[cfg(unix)]
const NO_PERMISSION: &str =
    "The server could not write this file: it has no permission. Your text is not saved yet.";
/// What a room reads when its page is not there to save any more.
const GONE: &str = "'alpha' is not there any more: it was deleted or moved outside this session.";
const LOCKED_ENG: &str =
    "'eng' is read-only; its owner or a manager switches read_only off in the domain policies";
const ROOM_SWITCH_ON: &str =
    "only a manager of 'eng', its owner or an instance admin may change `read_only`";

/// `eng` made private to `keeper`, with `ed` an editor member and `mgr` a
/// manager who is only an instance viewer.
async fn with_members(
    engine: &Engine,
    root: &std::path::Path,
) -> Arc<crystalline_service::rest::AuthStore> {
    use crystalline_service::rest::{AuthStore, MemberLevel, Role};
    let auth = Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap());
    for (name, role) in [
        ("keeper", Role::Editor),
        ("ed", Role::Editor),
        ("mgr", Role::Viewer),
    ] {
        auth.add_user(name, name, None, role, "pw12345678")
            .await
            .unwrap();
    }
    auth.set_domain_visibility("eng", true, "keeper")
        .await
        .unwrap();
    for (name, level) in [("ed", MemberLevel::Editor), ("mgr", MemberLevel::Manager)] {
        auth.upsert_domain_member("eng", name, level, None, "keeper")
            .await
            .unwrap();
    }
    engine.set_domain_access(Arc::new(crystalline_service::DomainAccess::new(
        auth.clone(),
    )));
    auth
}

fn user(account: &str) -> crystalline_service::Scope {
    crystalline_service::Scope::User {
        account: account.into(),
        admin: false,
    }
}

fn lock(dir: &std::path::Path) {
    let manifest = dir.join("MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        text.replacen("\n---\n", "\nread_only: on\n---\n", 1),
    )
    .unwrap();
}

/// A save that fails through a fault of the disk writes one WARN naming the
/// domain and the cause, and one INFO when the next save lands.
#[cfg(unix)]
#[tokio::test]
async fn a_failing_room_save_warns_once_and_recovers_at_info() {
    use std::os::unix::fs::PermissionsExt as _;
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    let (logs, _guard) = support::capture_logs();
    let dir = tmp.path().join("eng");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();

    let t0 = Instant::now();
    for (n, text) in ["A first unsaved rule", "A second unsaved rule"]
        .into_iter()
        .enumerate()
    {
        replace_all(&joined, &doc, &ALPHA.replace("A rule", text)).await;
        joined
            .session
            .handle_frame(joined.conn, &control::encode(&Control::Flush))
            .await;
        joined
            .session
            .tick_save(t0 + Duration::from_secs(10 * n as u64))
            .await;
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let warns: Vec<String> = logs
        .lines()
        .into_iter()
        .filter(|l| l.starts_with("WARN") && l.contains("co-editing save"))
        .collect();
    assert_eq!(warns.len(), 1, "{:?}", logs.lines());
    assert!(warns[0].contains("co-editing save failing"), "{warns:?}");
    assert!(warns[0].contains("key=\"eng\""), "{warns:?}");
    // The log names the page's own file and the reason; the room reads the
    // reason only, because anybody who may edit here reads it.
    let page = dir.join("alpha.md").display().to_string();
    assert!(warns[0].contains(&page), "{warns:?}");
    let Control::SaveFailed { detail } = next_control(&mut joined.rx).await else {
        panic!("the room hears the failure");
    };
    assert_eq!(detail, NO_PERMISSION);
    let folder = tmp.path().display().to_string();
    assert!(!detail.contains(&folder), "{detail}");
    // A person who joins now reads the same words in the greeting.
    let late = sessions.join("eng", "alpha", None).await.unwrap();
    let greeted = messages_of(&late.greeting)
        .into_iter()
        .find_map(|message| match message {
            Message::Custom(control::CONTROL_TAG, payload) => control::decode(&payload),
            _ => None,
        });
    let Some(Control::Hello {
        save_state, detail, ..
    }) = greeted
    else {
        panic!("the greeting opens with the hello");
    };
    assert_eq!(save_state, "failed");
    assert_eq!(detail.as_deref(), Some(NO_PERMISSION));
    // And hears it once: the second try failed for the same reason.
    while let Ok(frame) = joined.rx.try_recv() {
        assert!(control_of(&frame).is_none(), "the refusal is not repeated");
    }
    // The log still names the temporary file.
    assert!(
        logs.lines()
            .iter()
            .any(|l| l.starts_with("DEBUG") && l.contains(".alpha.md.tmp.")),
        "{:?}",
        logs.lines()
    );

    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(t0 + Duration::from_secs(60)).await;
    assert!(
        std::fs::read_to_string(dir.join("alpha.md"))
            .unwrap()
            .contains("A second unsaved rule"),
        "the save landed"
    );
    assert!(
        logs.lines()
            .iter()
            .any(|l| l.starts_with("INFO") && l.contains("co-editing save recovered")),
        "{:?}",
        logs.lines()
    );
}

/// A room with an unsaved line whose engram somebody deleted outside: the
/// deletion conflict stands, and its words come back with the room.
async fn deleted_room(root: &std::path::Path, sessions: &Arc<CollabSessions>) -> (Joined, String) {
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &ALPHA.replace("A rule", "An unsaved rule")).await;
    std::fs::remove_file(root.join("eng/alpha.md")).unwrap();
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let detail = next_deleted(&mut joined.rx).await;
    assert_eq!(detail, GONE);
    greets_without_the_folder(sessions, "alpha", root).await;
    (joined, detail)
}

/// A person who joins the room of `page` now is not told the server's folder.
async fn greets_without_the_folder(
    sessions: &Arc<CollabSessions>,
    page: &str,
    root: &std::path::Path,
) {
    let folder = root.display().to_string();
    let late = sessions.join("eng", page, None).await.unwrap();
    for message in messages_of(&late.greeting) {
        if let Message::Custom(_, payload) = message {
            let text = String::from_utf8(payload).unwrap();
            assert!(!text.contains(&folder), "{text}");
        }
    }
    late.session.remove_conn(late.conn).await;
}

/// The words of the deletion conflict that has to come next.
async fn next_deleted(rx: &mut tokio::sync::broadcast::Receiver<Frame>) -> String {
    let next = next_control(rx).await;
    let Control::Conflict {
        conflict_kind,
        theirs: None,
        detail,
    } = next
    else {
        panic!("a deletion conflict, not {next:?}");
    };
    assert_eq!(conflict_kind, "deleted");
    detail
}

/// An update that carries nothing, as a joining client answers the greeting.
async fn sync_nothing(joined: &Joined) {
    let empty = Doc::new()
        .transact()
        .encode_state_as_update_v1(&yrs::StateVector::default());
    joined
        .session
        .handle_frame(joined.conn, &frame_update(empty))
        .await;
}

async fn choose(joined: &Joined, choice: &str) {
    let resolve = Control::Resolve {
        choice: choice.into(),
    };
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&resolve))
        .await;
}

/// A restore the disk refuses: the room reads the reason without a path, the
/// question about the deletion is asked again right before it, and the log
/// keeps the file.
#[cfg(unix)]
#[tokio::test]
async fn a_restore_the_disk_refuses_asks_again_and_names_no_path() {
    use std::os::unix::fs::PermissionsExt as _;
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let (mut joined, asked) = deleted_room(tmp.path(), &sessions).await;
    let (logs, _guard) = support::capture_logs();
    let dir = tmp.path().join("eng");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    choose(&joined, "mine").await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(next_deleted(&mut joined.rx).await, asked);
    let Control::SaveFailed { detail } = next_control(&mut joined.rx).await else {
        panic!("the restore is refused");
    };
    assert_eq!(detail, NO_PERMISSION);
    let page = dir.join("alpha.md").display().to_string();
    assert!(
        logs.lines()
            .iter()
            .any(|l| l.starts_with("WARN") && l.contains(&page)),
        "{:?}",
        logs.lines()
    );
    // And the question is still open: the next try lands.
    choose(&joined, "mine").await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Saved { .. }
    ));
}

/// "Mine" while the domain is not registered any more: the room is told and
/// can still choose, where it used to ignore every choice after this one.
#[tokio::test]
async fn a_restore_into_a_domain_that_is_gone_keeps_the_question_open() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine.clone());
    let (mut joined, asked) = deleted_room(tmp.path(), &sessions).await;
    engine.domain_remove("eng").await.unwrap();

    choose(&joined, "mine").await;
    assert_eq!(next_deleted(&mut joined.rx).await, asked);
    let Control::SaveFailed { detail } = next_control(&mut joined.rx).await else {
        panic!("the restore is refused");
    };
    assert_eq!(
        detail,
        "The domain 'eng' cannot be opened any more. Your text is not saved yet."
    );
    choose(&joined, "theirs").await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Closed { .. }
    ));
}

/// Somebody types and takes it back before the save: nothing is written, and
/// the receipt says that nothing is pending. A client that only syncs gets
/// none.
#[tokio::test]
async fn typing_taken_back_before_the_save_gets_a_receipt() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    let path = tmp.path().join("eng/alpha.md");
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    joined.session.tick_save(Instant::now()).await;
    assert!(joined.rx.try_recv().is_err(), "a sync alone says nothing");

    append_line(&joined, &doc, "Typed and taken back.").await;
    replace_all(&joined, &doc, ALPHA).await;
    joined.session.tick_save(Instant::now()).await;
    let receipt = next_control(&mut joined.rx).await;
    assert!(matches!(receipt, Control::Saved { .. }), "{receipt:?}");
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        before,
        "nothing was written"
    );
    joined.session.tick_save(Instant::now()).await;
    assert!(joined.rx.try_recv().is_err(), "said once");
}

/// The receipt "mine" is owed goes with the next conflict: after "theirs"
/// ends that one, a client that only syncs hears nothing.
#[tokio::test]
async fn a_new_conflict_takes_the_owed_receipt_away() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    let path = tmp.path().join("eng/alpha.md");
    replace_all(&joined, &doc, &ALPHA.replace("A rule about alpha.", "MINE")).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    for (theirs, choice) in [("THEIRS", "mine"), ("THEIRS AGAIN", "theirs")] {
        std::fs::write(&path, ALPHA.replace("A rule about alpha.", theirs)).unwrap();
        joined.session.tick_save(Instant::now()).await;
        assert!(matches!(
            next_control(&mut joined.rx).await,
            Control::Conflict { .. }
        ));
        choose(&joined, choice).await;
    }
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Merged
    ));
    sync_nothing(&joined).await;
    joined.session.tick_save(Instant::now()).await;
    while let Ok(frame) = joined.rx.try_recv() {
        assert!(control_of(&frame).is_none(), "no receipt is owed any more");
    }
}

/// The same for the receipt of a "mine" that meets a deletion: the restore
/// says "Saved" once, and nothing after it.
#[tokio::test]
async fn a_deletion_takes_the_owed_receipt_away() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    let path = tmp.path().join("eng/alpha.md");
    replace_all(&joined, &doc, &ALPHA.replace("A rule about alpha.", "MINE")).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    std::fs::write(&path, ALPHA.replace("A rule about alpha.", "THEIRS")).unwrap();
    joined.session.tick_save(Instant::now()).await;
    let next = next_control(&mut joined.rx).await;
    let Control::Conflict { detail, .. } = next else {
        panic!("a conflict, not {next:?}");
    };
    assert_eq!(
        detail,
        "'alpha' was changed outside this session while you were typing"
    );
    std::fs::remove_file(&path).unwrap();
    choose(&joined, "mine").await;
    joined.session.tick_save(Instant::now()).await;
    next_deleted(&mut joined.rx).await;
    choose(&joined, "mine").await;
    assert!(matches!(
        next_control(&mut joined.rx).await,
        Control::Saved { .. }
    ));
    sync_nothing(&joined).await;
    joined.session.tick_save(Instant::now()).await;
    while let Ok(frame) = joined.rx.try_recv() {
        assert!(control_of(&frame).is_none(), "no receipt is owed any more");
    }
}

/// Somebody types a policy key and loses the domain before the save. The
/// others in the room read the rule, and not which domains that person sees.
#[tokio::test]
async fn a_policy_change_of_somebody_who_lost_the_domain_lists_no_domains() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let auth = with_members(&engine, tmp.path()).await;
    let manifest = tmp.path().join("eng/MANIFEST.md");
    let before = std::fs::read_to_string(&manifest).unwrap();
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions
        .join_as("eng", "manifest", None, user("ed"))
        .await
        .unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &reflection_on(&before)).await;
    assert!(auth.remove_domain_member("eng", "ed").await.unwrap());
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let next = next_control(&mut joined.rx).await;
    let Control::SaveFailed { detail } = next else {
        panic!("the change is refused, not {next:?}");
    };
    assert_eq!(
        detail,
        "only a manager of 'eng', its owner or an instance admin may change `reflection`"
    );
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), before);
}

/// A manager switches Reflection on in the MANIFEST room of a domain whose
/// record of the team's copy is broken. The room reads what is wrong and what
/// helps; the log has the file and the cause, as one WARN however often the
/// room tries.
#[tokio::test]
async fn a_broken_team_record_is_told_to_the_room_without_its_folder() {
    let (tmp, engine, _scratch) = engine_fixture_with(|cfg| {
        cfg.domains.get_mut("eng").unwrap().origin = Some(OriginConfig {
            repo: "acme/eng".into(),
            path: None,
            branch: None,
            poll_secs: None,
        });
    })
    .await;
    let _auth = with_members(&engine, tmp.path()).await;
    let dir = tmp.path().join("origins").join("eng");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("state.json"), "{ not json").unwrap();
    let manifest = tmp.path().join("eng/MANIFEST.md");
    let before = std::fs::read_to_string(&manifest).unwrap();
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions
        .join_as("eng", "manifest", None, user("mgr"))
        .await
        .unwrap();
    let doc = sync_client(&joined).await;
    let (logs, _guard) = support::capture_logs();
    replace_all(&joined, &doc, &reflection_on(&before)).await;
    let t0 = Instant::now();
    for n in 0..2 {
        joined
            .session
            .handle_frame(joined.conn, &control::encode(&Control::Flush))
            .await;
        joined
            .session
            .tick_save(t0 + Duration::from_secs(10 * n))
            .await;
    }
    let next = next_control(&mut joined.rx).await;
    let Control::SaveFailed { detail } = next else {
        panic!("the switch is refused, not {next:?}");
    };
    assert_eq!(
        detail,
        "the server cannot read its record of the team's copy of this domain, so it is unknown whether the team's copy still holds files in reflections/. Ask whoever runs this server to repair or remove that record (the next pull writes it again), then switch Reflection on"
    );
    greets_without_the_folder(&sessions, "manifest", tmp.path()).await;
    // The log quotes a value, which doubles the backslashes of a Windows path.
    let state = format!("{:?}", dir.join("state.json").display().to_string());
    let state = state.trim_matches('"').to_string();
    let warns: Vec<String> = logs
        .lines()
        .into_iter()
        .filter(|l| l.starts_with("WARN") && l.contains(&state))
        .collect();
    assert_eq!(warns.len(), 1, "{:?}", logs.lines());
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), before);
}

/// The room's text does not name the cause of a fault, so the log has to: a
/// second page that fails for another reason gets its own WARN, once.
#[cfg(unix)]
#[tokio::test]
async fn a_second_cause_of_failing_saves_is_warned_about_too() {
    use std::os::unix::fs::PermissionsExt as _;
    let (tmp, engine, _scratch) = engine_fixture().await;
    let dir = tmp.path().join("eng");
    std::fs::write(
        dir.join("beta.md"),
        ALPHA.replace("Alpha", "Beta").replace("alpha", "beta"),
    )
    .unwrap();
    engine.sync(None).await.unwrap();
    let sessions = CollabSessions::new(engine);
    let alpha = sessions.join("eng", "alpha", None).await.unwrap();
    let beta = sessions.join("eng", "beta", None).await.unwrap();
    let (alpha_doc, beta_doc) = (sync_client(&alpha).await, sync_client(&beta).await);
    append_line(&alpha, &alpha_doc, "Unsaved.").await;
    append_line(&beta, &beta_doc, "Unsaved.").await;
    // A folder stands where beta's file was, and nothing can be written.
    std::fs::remove_file(dir.join("beta.md")).unwrap();
    std::fs::create_dir(dir.join("beta.md")).unwrap();
    let (logs, _guard) = support::capture_logs();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let t0 = Instant::now();
    for n in 0..3 {
        for room in [&alpha, &beta] {
            room.session
                .handle_frame(room.conn, &control::encode(&Control::Flush))
                .await;
            room.session
                .tick_save(t0 + Duration::from_secs(10 * n))
                .await;
        }
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let warns: Vec<String> = logs
        .lines()
        .into_iter()
        .filter(|l| l.starts_with("WARN") && l.contains("co-editing save"))
        .collect();
    assert_eq!(warns.len(), 2, "{:?}", logs.lines());
    assert!(warns[0].contains("alpha.md"), "{warns:?}");
    assert!(warns[1].contains("beta.md"), "{warns:?}");
    assert!(warns[1].contains("for another reason"), "{warns:?}");
}

/// The engine's own answer to a save of a page that is gone names the page's
/// path in the domain: a web client or an agent reads it as it is.
#[tokio::test]
async fn a_save_of_a_page_that_is_gone_names_no_folder_of_the_server() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    std::fs::remove_file(tmp.path().join("eng/alpha.md")).unwrap();
    let err = engine
        .save_engram(
            &crystalline_service::params::SaveParams {
                domain: "eng".into(),
                identifier: "alpha".into(),
                content: ALPHA.into(),
                expected_checksum: "0".into(),
            },
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "engram 'alpha' in domain 'eng' has no file at alpha.md"
    );
}

/// "Restore mine" in a room over the folder writes as the machine owner
/// through `restore_engram`, whose write view refuses a read-only domain: the
/// conflict stands, the room hears the sentence, and nothing comes back.
#[tokio::test]
async fn restoring_into_a_read_only_domain_is_refused_and_the_file_stays_gone() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    let sessions = CollabSessions::new(engine);
    let mut joined = sessions.join("eng", "alpha", None).await.unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &ALPHA.replace("A rule", "An unsaved rule")).await;
    std::fs::remove_file(tmp.path().join("eng/alpha.md")).unwrap();
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let Control::Conflict { conflict_kind, .. } = next_control(&mut joined.rx).await else {
        panic!("deleted conflict");
    };
    assert_eq!(conflict_kind, "deleted");

    lock(&tmp.path().join("eng"));
    joined
        .session
        .handle_frame(
            joined.conn,
            &control::encode(&Control::Resolve {
                choice: "mine".into(),
            }),
        )
        .await;
    next_deleted(&mut joined.rx).await;
    let Control::SaveFailed { detail } = next_control(&mut joined.rx).await else {
        panic!("the restore is refused");
    };
    assert_eq!(detail, LOCKED_ENG);
    assert!(
        !tmp.path().join("eng/alpha.md").exists(),
        "nothing was restored"
    );
}

/// A room lands a policy change only when everybody who typed since the
/// last save may make it (decision D10): an editor's switch-on fails with
/// the policy rule, the room stays open, and the MANIFEST is unchanged.
#[tokio::test]
async fn a_room_does_not_switch_read_only_on() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    with_members(&engine, tmp.path()).await;
    let manifest = tmp.path().join("eng/MANIFEST.md");
    let before = std::fs::read_to_string(&manifest).unwrap();
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions
        .join_as("eng", "manifest", None, user("ed"))
        .await
        .unwrap();
    let doc = sync_client(&joined).await;
    replace_all(
        &joined,
        &doc,
        &before.replacen("\n---\n", "\nread_only: on\n---\n", 1),
    )
    .await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let Control::SaveFailed { detail } = next_control(&mut joined.rx).await else {
        panic!("a switch-on typed into a room is refused");
    };
    assert_eq!(detail, ROOM_SWITCH_ON);
    assert_eq!(
        std::fs::read_to_string(&manifest).unwrap(),
        before,
        "nothing landed"
    );
    assert!(!engine.domain_is_read_only("eng").await);
}

/// The same rule on "restore mine": a MANIFEST deleted on disk reads as
/// unlocked, so restoring a room text that says `read_only: on` is a
/// switch-on, and the room refuses it for an editor with the policy rule.
#[tokio::test]
async fn a_room_does_not_restore_a_switch_on() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    with_members(&engine, tmp.path()).await;
    let manifest = tmp.path().join("eng/MANIFEST.md");
    let before = std::fs::read_to_string(&manifest).unwrap();
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions
        .join_as("eng", "manifest", None, user("ed"))
        .await
        .unwrap();
    let doc = sync_client(&joined).await;
    append_line(&joined, &doc, "- one more line").await;
    std::fs::remove_file(&manifest).unwrap();
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let Control::Conflict { conflict_kind, .. } = next_control(&mut joined.rx).await else {
        panic!("the MANIFEST is gone");
    };
    assert_eq!(conflict_kind, "deleted");

    replace_all(
        &joined,
        &doc,
        &before.replacen("\n---\n", "\nread_only: on\n---\n", 1),
    )
    .await;
    joined
        .session
        .handle_frame(
            joined.conn,
            &control::encode(&Control::Resolve {
                choice: "mine".into(),
            }),
        )
        .await;
    next_deleted(&mut joined.rx).await;
    let Control::SaveFailed { detail } = next_control(&mut joined.rx).await else {
        panic!("the restore of a switch-on is refused");
    };
    assert_eq!(detail, ROOM_SWITCH_ON);
    assert!(!manifest.exists(), "nothing was restored");
}

/// The MANIFEST text with `reflection: on` added to its frontmatter.
fn reflection_on(text: &str) -> String {
    text.replacen("\n---\n", "\nreflection: on\n---\n", 1)
}

/// A policy key typed into a MANIFEST room is a manager's: an editor's
/// change of `reflection` fails with the key's rule and nothing lands.
#[tokio::test]
async fn an_editor_in_a_manifest_room_does_not_change_a_policy() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    with_members(&engine, tmp.path()).await;
    let manifest = tmp.path().join("eng/MANIFEST.md");
    let before = std::fs::read_to_string(&manifest).unwrap();
    let sessions = CollabSessions::new(engine.clone());
    let mut joined = sessions
        .join_as("eng", "manifest", None, user("ed"))
        .await
        .unwrap();
    let doc = sync_client(&joined).await;
    replace_all(&joined, &doc, &reflection_on(&before)).await;
    joined
        .session
        .handle_frame(joined.conn, &control::encode(&Control::Flush))
        .await;
    joined.session.tick_save(Instant::now()).await;
    let Control::SaveFailed { detail } = next_control(&mut joined.rx).await else {
        panic!("an editor's policy change is refused");
    };
    assert_eq!(
        detail,
        "only a manager of 'eng', its owner or an instance admin may change `reflection`"
    );
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), before);
}

/// A manager's change of `reflection` in a MANIFEST room lands, and so does
/// an editor's routing line.
#[tokio::test]
async fn a_manager_in_a_manifest_room_changes_a_policy() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    with_members(&engine, tmp.path()).await;
    let manifest = tmp.path().join("eng/MANIFEST.md");
    let before = std::fs::read_to_string(&manifest).unwrap();
    let sessions = CollabSessions::new(engine.clone());
    let mut editor = sessions
        .join_as("eng", "manifest", None, user("ed"))
        .await
        .unwrap();
    let doc = sync_client(&editor).await;
    append_line(&editor, &doc, "- Route here for build questions").await;
    editor
        .session
        .handle_frame(editor.conn, &control::encode(&Control::Flush))
        .await;
    editor.session.tick_save(Instant::now()).await;
    let Control::Saved { .. } = next_control(&mut editor.rx).await else {
        panic!("an editor's routing line lands");
    };
    let routed = std::fs::read_to_string(&manifest).unwrap();
    assert!(
        routed.contains("- Route here for build questions"),
        "{routed}"
    );

    let mut manager = sessions
        .join_as("eng", "manifest", None, user("mgr"))
        .await
        .unwrap();
    let doc = sync_client(&manager).await;
    replace_all(&manager, &doc, &reflection_on(&routed)).await;
    manager
        .session
        .handle_frame(manager.conn, &control::encode(&Control::Flush))
        .await;
    manager.session.tick_save(Instant::now()).await;
    let Control::Saved { .. } = next_control(&mut manager.rx).await else {
        panic!("a manager's policy change lands");
    };
    let after = std::fs::read_to_string(&manifest).unwrap();
    assert!(after.contains("\nreflection: on\n"), "{after}");
    assert_ne!(after, before);
}

/// An editor's unsaved routing line and a manager's `reflection` change in
/// one MANIFEST room: the save is refused, since the editor may not change
/// the key, and the refusal says that the editor's unsaved edits are what
/// hold the save back.
#[tokio::test]
async fn a_mixed_manifest_room_says_whose_edits_hold_the_save_back() {
    let (tmp, engine, _scratch) = engine_fixture().await;
    with_members(&engine, tmp.path()).await;
    let manifest = tmp.path().join("eng/MANIFEST.md");
    let before = std::fs::read_to_string(&manifest).unwrap();
    let sessions = CollabSessions::new(engine.clone());
    let editor = sessions
        .join_as("eng", "manifest", None, user("ed"))
        .await
        .unwrap();
    let doc = sync_client(&editor).await;
    append_line(&editor, &doc, "- Route here for build questions").await;

    let mut manager = sessions
        .join_as("eng", "manifest", None, user("mgr"))
        .await
        .unwrap();
    let doc = sync_client(&manager).await;
    let current = {
        let text = doc.get_or_insert_text("content");
        text.get_string(&doc.transact())
    };
    assert!(current.contains("- Route here for build questions"));
    replace_all(&manager, &doc, &reflection_on(&current)).await;
    manager
        .session
        .handle_frame(manager.conn, &control::encode(&Control::Flush))
        .await;
    manager.session.tick_save(Instant::now()).await;
    let Control::SaveFailed { detail } = next_control(&mut manager.rx).await else {
        panic!("the room save is refused");
    };
    assert_eq!(
        detail,
        "only a manager of 'eng', its owner or an instance admin may change `reflection`. \
         Unsaved edits in this room by someone who may not change it hold the save back."
    );
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), before);
}

//! The note that remembers a run that ended badly while a model was on the
//! graphics card.
//!
//! A mistake in a card's driver can end the whole process, and then no code of
//! ours is left to say so. So the file `gpu-in-use` in the state folder says
//! `open` for as long as a model is on the card. A start that finds it open
//! knows that the last run did not end well, and after [`MAX_BAD_ENDS`] such
//! runs the card is left alone until the add-on or Crystalline changes, or
//! until a person asks for another try ([`retry`]).
//!
//! Only the daemon uses the card, and only it writes the file: a second
//! process would take the first one's open note for a bad end.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{is_in_use, sync_folder};
use crate::config::write_fence;

/// After this many bad ends the card is not used.
pub const MAX_BAD_ENDS: u32 = 2;

const MARKER_FILE: &str = "gpu-in-use";

/// Every note has this length, filled up with spaces. So a write covers the
/// old note as a whole, and no end of it is ever left behind the new one.
const NOTE_BYTES: usize = 256;

/// More than any note we write.
const MAX_MARKER_BYTES: u64 = 4 * 1024;

/// What the file says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// How many runs ended while a model was on the card, since the last one
    /// that proved the card and then ended well or ran for long enough
    /// ([`CardUse::on_healthy`]).
    pub bad_ends: u32,
    /// Whether a model is on the card now, or was when the run ended badly.
    pub open: bool,
    /// The add-on version of the run that wrote it.
    pub addon: String,
    /// The Crystalline version of the run that wrote it.
    pub crystalline: String,
}

/// Whether the earlier runs allow the use of the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum GpuAllowed {
    /// They do.
    Yes,
    /// Too many of them ended badly.
    No,
}

/// What a start makes of the note the last run left. Another add-on or
/// another Crystalline starts to count again, and a note that is still open
/// is one more bad end.
pub fn on_start(marker: Option<Marker>, addon: &str, crystalline: &str) -> (Marker, GpuAllowed) {
    let bad_ends = marker
        .filter(|last| last.addon == addon && last.crystalline == crystalline)
        .map_or(0, |last| last.bad_ends.saturating_add(last.open.into()));
    let allowed = if bad_ends < MAX_BAD_ENDS {
        GpuAllowed::Yes
    } else {
        GpuAllowed::No
    };
    let marker = Marker {
        bad_ends,
        open: false,
        addon: addon.to_string(),
        crystalline: crystalline.to_string(),
    };
    (marker, allowed)
}

/// Where the note is.
pub fn marker_path(state_dir: &Path) -> PathBuf {
    state_dir.join(MARKER_FILE)
}

/// The note as it is on disk. A file that is missing, cannot be read or says
/// something else counts as no note.
pub fn read_marker(state_dir: &Path) -> Option<Marker> {
    let mut text = Vec::new();
    File::open(marker_path(state_dir))
        .ok()?
        .take(MAX_MARKER_BYTES)
        .read_to_end(&mut text)
        .ok()?;
    serde_json::from_slice(&text).ok()
}

/// Forgets the bad ends, so the next start tries the card again; `false` when
/// there was nothing to forget. Call it when no daemon runs: a daemon that
/// uses the card writes its own count again when it stops.
pub fn retry(state_dir: &Path) -> io::Result<bool> {
    let path = marker_path(state_dir);
    write_fence::check_io(write_fence::fence(), &path)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// The use of the card in this run, for all models together.
#[derive(Debug)]
pub struct CardUse {
    state_dir: PathBuf,
    marker: Marker,
    sessions: usize,
    proven: bool,
}

impl CardUse {
    /// Reads what the last run left. It writes nothing: a run that never puts
    /// a model on the card changes nothing for the next one.
    pub fn start(state_dir: &Path, addon: &str, crystalline: &str) -> (Self, GpuAllowed) {
        let (marker, allowed) = on_start(read_marker(state_dir), addon, crystalline);
        let card = Self {
            state_dir: state_dir.to_path_buf(),
            marker,
            sessions: 0,
            proven: false,
        };
        (card, allowed)
    }

    /// Call this before a model goes on the card. The first one opens the
    /// note, and it is on the disk when this returns. After an error the model
    /// must not go on the card, and there is nothing to close.
    pub fn on_session_open(&mut self) -> io::Result<()> {
        if self.sessions == 0 {
            let open = Marker {
                open: true,
                ..self.marker.clone()
            };
            if let Err(err) = write_marker(&self.state_dir, &open) {
                // It may stand in the file all the same, and the next start
                // would count a bad end that never was.
                let _ = write_marker(&self.state_dir, &self.marker);
                return Err(err);
            }
            self.marker = open;
        }
        self.sessions += 1;
        Ok(())
    }

    /// The card calculated correctly in this run.
    pub fn on_card_proven(&mut self) {
        self.proven = true;
    }

    /// A model gave the card up while it ran, so the proof says nothing any
    /// more. The earlier bad ends stay until the card is proven again.
    pub fn on_card_lost(&mut self) {
        self.proven = false;
    }

    /// Call this when a proven card has run for so long that the earlier bad
    /// ends say nothing about it any more. It forgets them, and the note stays
    /// open. So two power cuts months apart do not close the card. Without a
    /// model on the card or without a proof it does nothing. After an error
    /// the count is as it was, and the call can be made again.
    pub fn on_healthy(&mut self) -> io::Result<()> {
        if self.sessions == 0 || !self.proven || self.marker.bad_ends == 0 {
            return Ok(());
        }
        let healthy = Marker {
            bad_ends: 0,
            ..self.marker.clone()
        };
        write_marker(&self.state_dir, &healthy)?;
        self.marker = healthy;
        Ok(())
    }

    /// Call this after a model left the card, once for each
    /// [`CardUse::on_session_open`] that went well. The last one closes the
    /// note, and forgets the earlier bad ends when the card was proven in
    /// this run. After an error the note is still open, so the next start
    /// counts one bad end too many.
    pub fn on_clean_close(&mut self) -> io::Result<()> {
        if self.sessions == 0 {
            return Ok(());
        }
        self.sessions -= 1;
        if self.sessions > 0 {
            return Ok(());
        }
        self.marker.open = false;
        if self.proven {
            self.marker.bad_ends = 0;
        }
        write_marker(&self.state_dir, &self.marker)?;
        // The next model may get another card, and that one needs a proof of
        // its own before it may forget anything.
        self.proven = false;
        Ok(())
    }
}

/// Writes the note so that it lasts through a crash of the system: into the
/// file itself, then synced. A new file that takes the name would not do,
/// because Windows may write the change of a name to the disk later, and no
/// call waits for that. The note is smaller than a sector and always as long
/// as the last one ([`NOTE_BYTES`]), so it is one overwrite.
fn write_marker(state_dir: &Path, marker: &Marker) -> io::Result<()> {
    let path = marker_path(state_dir);
    write_fence::check_io(write_fence::fence(), &path)?;
    crate::owner_only::ensure_private_dir(state_dir)?;
    let mut text = serde_json::to_vec(marker)?;
    text.resize(text.len().max(NOTE_BYTES), b' ');
    let mut file = open_patiently(|| {
        // Not emptied first: a full disk would then lose the old note.
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
    })?;
    file.write_all(&text)?;
    // Changes nothing but a file that was not ours.
    file.set_len(text.len() as u64)?;
    sync(&file)?;
    // For the first note, whose name is new.
    sync_folder(state_dir);
    Ok(())
}

fn sync(file: &File) -> io::Result<()> {
    #[cfg(test)]
    if tests::SYNC_FAILS.take() {
        return Err(io::Error::other("not synced"));
    }
    file.sync_all()
}

/// Opens the note, with a few more tries while something else has it: a virus
/// scanner looks at a file for a moment after each change.
fn open_patiently(mut open: impl FnMut() -> io::Result<File>) -> io::Result<File> {
    for _ in 0..5 {
        match open() {
            Err(err) if is_in_use(&err) => std::thread::sleep(Duration::from_millis(50)),
            done => return done,
        }
    }
    open()
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Lets the next sync of a note fail, once.
        pub(super) static SYNC_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn marker(bad_ends: u32, open: bool) -> Marker {
        Marker {
            bad_ends,
            open,
            addon: "a1".to_string(),
            crystalline: "c1".to_string(),
        }
    }

    fn start(state: &Path) -> (CardUse, GpuAllowed) {
        CardUse::start(state, "a1", "c1")
    }

    /// A run that dies with a model on the card.
    fn bad_end(state: &Path) {
        let (mut card, _) = start(state);
        card.on_session_open().unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn a_start_counts_an_open_note_as_a_bad_end() {
        for (found, bad_ends, allowed) in [
            (None, 0, GpuAllowed::Yes),
            (Some(marker(0, false)), 0, GpuAllowed::Yes),
            (Some(marker(0, true)), 1, GpuAllowed::Yes),
            (Some(marker(1, false)), 1, GpuAllowed::Yes),
            (Some(marker(1, true)), 2, GpuAllowed::No),
            (Some(marker(2, false)), 2, GpuAllowed::No),
            (Some(marker(u32::MAX, true)), u32::MAX, GpuAllowed::No),
        ] {
            assert_eq!(
                on_start(found.clone(), "a1", "c1"),
                (marker(bad_ends, false), allowed),
                "{found:?}"
            );
        }
    }

    #[test]
    fn another_version_starts_to_count_again() {
        for (addon, crystalline) in [("a2", "c1"), ("a1", "c2")] {
            let (now, allowed) = on_start(Some(marker(2, true)), addon, crystalline);
            assert_eq!(allowed, GpuAllowed::Yes);
            assert_eq!((now.bad_ends, now.open), (0, false));
            assert_eq!((&*now.addon, &*now.crystalline), (addon, crystalline));
        }
    }

    #[test]
    fn a_clean_run_leaves_a_closed_note() {
        let state = tempfile::tempdir().unwrap();
        let (mut card, allowed) = start(state.path());
        assert_eq!(allowed, GpuAllowed::Yes);
        assert_eq!(names(state.path()), [""; 0], "a start writes nothing");
        card.on_session_open().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(0, true)));
        card.on_card_proven();
        card.on_clean_close().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(0, false)));
        assert_eq!(names(state.path()), [MARKER_FILE], "no file beside it");
    }

    #[test]
    fn the_file_has_the_four_fields_of_its_format() {
        let state = tempfile::tempdir().unwrap();
        bad_end(state.path());
        let text = std::fs::read_to_string(state.path().join("gpu-in-use")).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "bad_ends": 0, "open": true, "addon": "a1", "crystalline": "c1"
            })
        );
    }

    /// Every model left the card, the add-on picks one again, and this time
    /// nothing proves it.
    #[test]
    fn a_proof_holds_only_until_the_last_model_left_the_card() {
        let state = tempfile::tempdir().unwrap();
        let (mut card, _) = start(state.path());
        card.on_session_open().unwrap();
        card.on_card_proven();
        card.on_clean_close().unwrap();
        // As if a run had ended badly.
        card.marker.bad_ends = 1;
        card.on_session_open().unwrap();
        card.on_healthy().unwrap();
        card.on_clean_close().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(1, false)));
    }

    #[test]
    fn a_proven_clean_run_forgets_one_bad_end() {
        let state = tempfile::tempdir().unwrap();
        bad_end(state.path());
        let (mut card, allowed) = start(state.path());
        assert_eq!(allowed, GpuAllowed::Yes);
        card.on_session_open().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(1, true)));
        card.on_card_proven();
        card.on_clean_close().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(0, false)));
    }

    #[test]
    fn a_clean_run_without_a_proof_keeps_the_count() {
        let state = tempfile::tempdir().unwrap();
        bad_end(state.path());
        let (mut card, _) = start(state.path());
        card.on_session_open().unwrap();
        card.on_clean_close().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(1, false)));
    }

    #[test]
    fn two_bad_ends_close_the_card_until_a_person_asks_again() {
        let state = tempfile::tempdir().unwrap();
        bad_end(state.path());
        bad_end(state.path());
        for _ in 0..2 {
            assert_eq!(start(state.path()).1, GpuAllowed::No);
        }
        assert!(retry(state.path()).unwrap());
        assert_eq!(start(state.path()).1, GpuAllowed::Yes);
        assert!(!retry(state.path()).unwrap(), "nothing left to forget");
    }

    #[test]
    fn a_card_that_runs_well_for_long_forgets_the_bad_ends_and_stays_open() {
        let state = tempfile::tempdir().unwrap();
        bad_end(state.path());
        let (mut card, _) = start(state.path());
        // Nothing to say before a model is on the card and proven.
        card.on_healthy().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(0, true)));
        card.on_session_open().unwrap();
        card.on_healthy().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(1, true)));
        card.on_card_proven();
        card.on_healthy().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(0, true)));
        // The power goes: one bad end, not two.
        drop(card);
        let (_, allowed) = start(state.path());
        assert_eq!(allowed, GpuAllowed::Yes);
    }

    #[test]
    fn a_count_that_cannot_be_written_stays_and_is_tried_again() {
        let state = tempfile::tempdir().unwrap();
        bad_end(state.path());
        let (mut card, _) = start(state.path());
        card.on_session_open().unwrap();
        card.on_card_proven();
        let path = marker_path(state.path());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        card.on_healthy().unwrap_err();
        std::fs::remove_dir(&path).unwrap();
        card.on_healthy().unwrap();
        assert_eq!(read_marker(state.path()), Some(marker(0, true)));
    }

    /// A process can end between two steps of a write, so no step may be
    /// needed to cut the end of a longer note away.
    #[test]
    fn every_note_has_the_same_length() {
        let state = tempfile::tempdir().unwrap();
        for note in [marker(0, false), marker(0, true), marker(u32::MAX, false)] {
            write_marker(state.path(), &note).unwrap();
            assert_eq!(read_marker(state.path()), Some(note));
            let written = std::fs::metadata(marker_path(state.path())).unwrap();
            assert_eq!(written.len(), NOTE_BYTES as u64);
        }
    }

    #[test]
    fn an_open_that_fails_after_the_write_counts_no_bad_end() {
        let state = tempfile::tempdir().unwrap();
        bad_end(state.path());
        let (mut card, _) = start(state.path());
        SYNC_FAILS.set(true);
        card.on_session_open().unwrap_err();
        assert_eq!(read_marker(state.path()), Some(marker(1, false)));
        assert_eq!(start(state.path()).1, GpuAllowed::Yes);
    }

    /// The change of a name is not on the disk for sure on Windows.
    #[cfg(unix)]
    #[test]
    fn the_note_is_written_into_the_same_file() {
        use std::os::unix::fs::MetadataExt;
        let state = tempfile::tempdir().unwrap();
        let path = marker_path(state.path());
        // Longer than the next one, so its end must go.
        std::fs::write(
            &path,
            format!("{}{}", r#"{"bad_ends":0}"#, " x".repeat(300)),
        )
        .unwrap();
        let before = std::fs::metadata(&path).unwrap().ino();
        bad_end(state.path());
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), before);
        assert_eq!(read_marker(state.path()), Some(marker(0, true)));
    }

    #[test]
    fn a_note_that_a_scanner_has_open_is_tried_again() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("note");
        let busy = || io::Error::from(io::ErrorKind::ResourceBusy);
        let tries = std::cell::Cell::new(0);
        let open = |refused: u32| {
            tries.set(0);
            open_patiently(|| {
                tries.set(tries.get() + 1);
                if tries.get() <= refused {
                    Err(busy())
                } else {
                    File::create(&path)
                }
            })
        };
        open(2).unwrap();
        assert_eq!(tries.get(), 3);
        assert_eq!(open(100).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(tries.get(), 6, "it gives up");
        // Another error is no reason to wait.
        tries.set(0);
        open_patiently(|| {
            tries.set(tries.get() + 1);
            Err(io::ErrorKind::StorageFull.into())
        })
        .unwrap_err();
        assert_eq!(tries.get(), 1);
    }

    #[test]
    fn the_note_stays_open_until_the_last_model_is_gone() {
        let state = tempfile::tempdir().unwrap();
        let (mut card, _) = start(state.path());
        card.on_session_open().unwrap();
        card.on_session_open().unwrap();
        card.on_clean_close().unwrap();
        assert!(read_marker(state.path()).unwrap().open);
        card.on_clean_close().unwrap();
        assert!(!read_marker(state.path()).unwrap().open);
        // One close too many is harmless, and a model can come back.
        card.on_clean_close().unwrap();
        card.on_session_open().unwrap();
        assert!(read_marker(state.path()).unwrap().open);
    }

    #[test]
    fn a_file_that_says_nothing_useful_counts_as_no_note() {
        let state = tempfile::tempdir().unwrap();
        let path = marker_path(state.path());
        let long = format!(
            "{}{}",
            " ".repeat(5000),
            r#"{"bad_ends":2,"open":true,"addon":"a1","crystalline":"c1"}"#
        );
        for text in ["", "{", r#"{"bad_ends": 2}"#, &long] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(read_marker(state.path()), None);
        }
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(start(state.path()).1, GpuAllowed::Yes);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(read_marker(state.path()), None);
    }

    #[test]
    fn a_note_that_cannot_be_written_is_an_error_and_opens_nothing() {
        let state = tempfile::tempdir().unwrap();
        let path = marker_path(state.path());
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("in-the-way"), "").unwrap();
        let (mut card, _) = start(state.path());
        card.on_session_open().unwrap_err();
        assert_eq!(names(state.path()), [MARKER_FILE], "no file beside it");
        // The next model tries again.
        std::fs::remove_dir_all(&path).unwrap();
        card.on_session_open().unwrap();
        assert!(read_marker(state.path()).unwrap().open);
    }
}

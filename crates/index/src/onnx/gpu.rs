//! The one gate in front of a graphics card, for every local model.
//!
//! The first session on a card can end the process, and it picks the card for
//! the ones after it: the plug-in asks for a card once and ignores the device
//! that a session names. It forgets the card when its last session ends, and
//! the next session picks again. So one decision about the card holds for the
//! whole process, but the proof that the plug-in took that card holds only
//! without a break: as long as at least one session lives. And as long as a
//! model may be the first one, no other passes the gate.
//!
//! All sessions share the one device that the plug-in has open. When the
//! driver resets, every session loses it, whichever model caused that, and
//! each model leaves the card with its next call. The plug-in opens a new
//! device only after no session was left, see [`Gate::emptied`].
//!
//! A run that ended while a model was on the card is remembered on disk
//! ([`CardUse`]), and after two of them the gate stays closed. One process
//! alone can keep that note, so only the daemon passes the gate.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use crystalline_core::addon::{ADDON_VERSION, CardUse, GpuAllowed};

use super::card::{Card, CardChoice, ListedDevice, choose_card};
use super::guard::DeveloperMode;
use super::proof::{AdapterUse, CardCheck, Proof, prove_card, rises};
use crate::device::{CpuReason, DeveloperModeWhy, one_line, panic_text, remember_runtime_failure};
use crate::error::IndexError;

/// How long a load waits for a session that is just ending. It frees memory
/// and takes far less.
const LEAVE_LIMIT: Duration = Duration::from_secs(20);

/// After this time on a proven card the earlier bad ends say nothing about it
/// any more.
const HEALTHY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a load waits for a driver that frees memory late.
const SETTLE_LIMIT: Duration = Duration::from_secs(2);
const SETTLE_STEP: Duration = Duration::from_millis(100);

/// How far above the first reading a card may be and count as free, in
/// bytes. Half of what proves a card.
const SETTLED: u64 = 64 << 20;

/// Whether no card is far above the first reading.
fn is_near(first: &[AdapterUse], now: &[AdapterUse]) -> bool {
    let used = |card: &AdapterUse| card.local + card.non_local;
    now.iter().all(|card| {
        first
            .iter()
            .find(|other| other.luid == card.luid)
            .is_none_or(|other| used(card) <= used(other) + SETTLED)
    })
}

/// The first output of a model: its shape and its numbers.
pub(crate) type Output = (Vec<usize>, Vec<f32>);

/// A model that takes token ids and is run by ONNX Runtime.
pub(crate) trait TokenModel: Send + Sync {
    /// Runs `rows` rows of `len` tokens each, one after the other in every
    /// list. The model gets the lists it has an input for.
    fn run(
        &self,
        ids: &[i64],
        mask: &[i64],
        token_types: Option<&[i64]>,
        rows: usize,
        len: usize,
    ) -> Result<Output, String>;
}

/// The list for each input that the model names, in the model's order. A list
/// it does not name is left out, and an input without a list is an error.
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
pub(crate) fn lists_for<'a, 'l>(
    inputs: &'a [String],
    ids: &'l [i64],
    mask: &'l [i64],
    token_types: Option<&'l [i64]>,
) -> Result<Vec<(&'a str, &'l [i64])>, String> {
    inputs
        .iter()
        .map(|name| {
            let list = match name.as_str() {
                "input_ids" => Some(ids),
                "attention_mask" => Some(mask),
                "token_type_ids" => token_types,
                _ => None,
            };
            list.map(|list| (name.as_str(), list))
                .ok_or_else(|| format!("nothing to give to the model's input {name}"))
        })
        .collect()
}

/// What a load needs from the add-on. The loaded runtime is the real one, and
/// a test's own shows which questions are asked, in which order.
pub(crate) trait AddOn {
    /// Every device the add-on lists. The first call loads the graphics
    /// plug-in, so it comes after every question that can forbid the card.
    fn devices(&self) -> Result<&[ListedDevice], CpuReason>;
    /// Whether Windows Developer Mode is on, read at every call.
    fn developer_mode(&self) -> DeveloperMode;
    /// Whether this process is the daemon, the only one that uses a card.
    fn is_the_daemon(&self) -> bool;
    /// The folder for the note about runs that ended badly.
    fn state_dir(&self) -> Option<PathBuf>;
    /// Whether Direct3D 12 would open this card. Nothing is opened.
    fn card_opens(&self, card: &Card) -> Result<(), String>;
    /// How much memory of each card this process uses now.
    fn adapter_use(&self) -> Result<Vec<AdapterUse>, String>;
    /// Waits between two readings of the memory.
    fn pause(&self, time: Duration);
    /// Whether a tester keeps a card that nothing proved.
    fn trusts_the_pick(&self) -> bool;
    /// Loads a model on the CPU, with no plug-in and no card.
    fn on_cpu(&self, file: &Path) -> Result<Box<dyn TokenModel>, String>;
    /// Loads a model on this card. Only for a card from an open gate.
    fn on_card(&self, card: &Card, file: &Path) -> Result<Box<dyn TokenModel>, String>;
}

/// The answer of [`Gate::open`].
pub(crate) enum CardGate<'a> {
    Open(OpenGate<'a>),
    Closed(CpuReason),
}

/// The gate, with the decision once there is one.
pub(crate) struct Gate {
    decided: Mutex<Option<Result<Card, CpuReason>>>,
    sessions: Arc<Sessions>,
}

/// The gate of this process.
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
pub(crate) static CARD_GATE: std::sync::LazyLock<Gate> = std::sync::LazyLock::new(Gate::new);

impl Gate {
    pub(crate) fn new() -> Gate {
        Gate {
            decided: Mutex::new(None),
            sessions: Arc::default(),
        }
    }

    /// Asks for the card for a model that needs `need_mb` of video memory.
    ///
    /// The first answer about the card stays, whatever a later device list
    /// says; only the memory is compared for each model. What would end the
    /// process is asked again each time, because the plug-in opens the card
    /// anew when a session starts and no other one is left. Once that closed
    /// the gate, it stays closed.
    ///
    /// Waits while another model has the gate open, so never call it on an
    /// async thread.
    pub(crate) fn open(&self, addon: &dyn AddOn, need_mb: u64) -> CardGate<'_> {
        let mut decided = lock(&self.decided);
        // Not taken out: a question can panic, and the answer stays then.
        let decision = match decided.clone() {
            Some(Err(reason)) => Err(reason),
            Some(Ok(card)) => decide(addon, &self.sessions, Some(card)),
            None => decide(addon, &self.sessions, None),
        };
        *decided = Some(decision.clone());
        let card = match decision {
            Ok(card) => card,
            Err(reason) => return CardGate::Closed(reason),
        };
        match card.fits(need_mb) {
            Ok(()) => CardGate::Open(OpenGate {
                card,
                decided,
                sessions: &self.sessions,
            }),
            Err(why) => CardGate::Closed(CpuReason::NoCard(why.to_string())),
        }
    }

    /// How often the last session left the card in this process. After it the
    /// next one opens the card anew and is proven again. Never waits: `None`
    /// while somebody else looks, and for good when the process ends.
    pub(crate) fn emptied(&self) -> Option<u64> {
        let state = self.sessions.state.try_lock().ok()?;
        (!state.left).then_some(state.emptied)
    }

    /// A model gives the card up while it runs. Call it before its session
    /// goes. Until the card is empty it counts as not proven, so the earlier
    /// bad ends stay in the note. Answers how often the card was empty before.
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
    pub(crate) fn lost(&self) -> u64 {
        let mut state = lock(&self.sessions.state);
        state.lost = true;
        state.proven_since = None;
        if let Some((note, _)) = &mut state.note {
            note.on_card_lost();
        }
        state.emptied
    }

    /// The process ends in good order. See [`leave_card`](super::leave_card).
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
    pub(crate) fn leave(&self) {
        self.sessions.leave();
    }

    /// Forgets earlier bad ends when the card has run for [`HEALTHY_AFTER`]
    /// by `now`.
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
    pub(crate) fn healthy(&self, now: Instant) {
        self.sessions.healthy(now);
    }

    /// Counts a session that is not there, note included, and never ends it.
    /// So a test sees the note of a real daemon without a card.
    #[cfg(all(
        debug_assertions,
        any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere")
    ))]
    pub(crate) fn hold_for_a_test(&self, state_dir: &Path) {
        self.sessions.read_note(state_dir);
        match self.sessions.enter() {
            Ok(counted) => std::mem::forget(counted),
            Err(why) => tracing::warn!("test hook: {why}"),
        }
    }

    /// What the last load of each model on the card measured.
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
    pub(crate) fn checks(&self) -> Vec<CardCheck> {
        lock(&self.sessions.state).checks.clone()
    }
}

fn decide(
    addon: &dyn AddOn,
    sessions: &Sessions,
    earlier: Option<Card>,
) -> Result<Card, CpuReason> {
    // The memory is no part of the decision that stays.
    let choose = || match choose_card(addon.devices()?, 0) {
        CardChoice::Card(card) => Ok(card),
        CardChoice::None(why) => Err(CpuReason::NoCard(why.to_string())),
    };
    if !addon.is_the_daemon() {
        // Without a card nobody uses it, the daemon neither. The note stays
        // as it is.
        return choose().and(Err(CpuReason::OnlyDaemon));
    }
    if sessions.ended_badly(addon)? {
        return Err(CpuReason::BadEnds);
    }
    match addon.developer_mode() {
        DeveloperMode::Off => {}
        DeveloperMode::On => return Err(CpuReason::DeveloperMode(DeveloperModeWhy::On)),
        DeveloperMode::Unknown => {
            return Err(CpuReason::DeveloperMode(DeveloperModeWhy::Unknown));
        }
    }
    earlier.map_or_else(choose, Ok)
}

/// A model that ran on the card and what came out of the comparison with the
/// reference.
pub(crate) struct Checked<T> {
    pub(crate) model: T,
    /// The largest difference between a number and its reference.
    pub(crate) difference: f32,
    /// Why the numbers are too far off, when they are.
    pub(crate) wrong: Option<String>,
}

/// The card a model may use. No other model passes the gate before this is
/// dropped.
pub(crate) struct OpenGate<'a> {
    pub(crate) card: Card,
    decided: MutexGuard<'a, Option<Result<Card, CpuReason>>>,
    sessions: &'a Arc<Sessions>,
}

impl OpenGate<'_> {
    /// Asks again for what can change and would end the process, and whether
    /// Direct3D 12 would open the card at all. The plug-in ends the process
    /// more easily than it returns an error, so a card that is known to fail
    /// never gets there. Load the model directly after this.
    pub(crate) fn ask_again(mut self, addon: &dyn AddOn) -> Result<Self, CpuReason> {
        let decision = decide(addon, self.sessions, Some(self.card.clone())).and_then(|card| {
            addon.card_opens(&card).map(|()| card).map_err(|why| {
                CpuReason::Fallback(format!(
                    "Windows cannot open the graphics card with Direct3D 12: {why}. A newer graphics \
                     driver may help."
                ))
            })
        });
        *self.decided = Some(decision.clone());
        decision.map(|_| self)
    }

    /// Loads `what` on the card, runs it with `check`, and gives it out only
    /// when its numbers are right and the memory shows that the plug-in took
    /// this card.
    ///
    /// A card that is not proven closes the gate for the process: the plug-in
    /// would pick the same one again. Every other failure, a panic included,
    /// keeps this one model off the card until the process ends; only
    /// [`Return`](crate::device::Return) lifts that, once.
    pub(crate) fn load<T>(
        self,
        addon: &dyn AddOn,
        what: &str,
        file: &Path,
        check: impl FnOnce(Box<dyn TokenModel>) -> Result<Checked<T>, IndexError>,
    ) -> Result<T, CpuReason> {
        // Without the note there was no session, so this says nothing about the
        // card, and the next load asks again.
        let no_note = Cell::new(false);
        let attempt = AssertUnwindSafe(|| self.load_and_prove(addon, what, file, check, &no_note));
        let loaded = catch_unwind(attempt).unwrap_or_else(|payload| {
            Err(CpuReason::Fallback(format!(
                "webgpu panicked: {}",
                panic_text(payload.as_ref())
            )))
        });
        if let Err(CpuReason::Fallback(why)) = &loaded
            && !no_note.get()
        {
            remember_runtime_failure(what, why);
        }
        loaded
    }

    fn load_and_prove<T>(
        mut self,
        addon: &dyn AddOn,
        what: &str,
        file: &Path,
        check: impl FnOnce(Box<dyn TokenModel>) -> Result<Checked<T>, IndexError>,
        no_note: &Cell<bool>,
    ) -> Result<T, CpuReason> {
        let started = Instant::now();
        // Kept until the new session is there, so the plug-in cannot forget
        // the card in between.
        let earlier = self.sessions.living()?;
        let before = match &earlier {
            Some(_) => None,
            None => Some(self.sessions.settled_use(addon)),
        };
        if let Some(Err(why)) = &before {
            // Nothing could prove the card afterwards.
            self.doubt(addon, what, why)?;
        }

        // On disk before the session: that one can end the process.
        let counted = self.sessions.enter().inspect_err(|_| no_note.set(true))?;
        let session = self
            .sessions
            .start(counted, || addon.on_card(&self.card, file))
            .map_err(|why| CpuReason::Fallback(format!("webgpu failed: {}", one_line(&why))))?;
        drop(earlier);
        let checked = check(Box::new(session)).map_err(|error| match error {
            IndexError::Device(reason) => reason,
            error => {
                CpuReason::Fallback(format!("webgpu failed: {}", one_line(&error.to_string())))
            }
        })?;

        let (kept, proof) = match before {
            None => (lock(&self.sessions.state).kept.clone(), None),
            Some(before) => {
                let readings = before.and_then(|before| Ok((before, addon.adapter_use()?)));
                let (rises, proof) = match readings {
                    Ok((before, after)) => (
                        rises(&before, &after),
                        prove_card(self.card.luid, &before, &after),
                    ),
                    Err(why) => (Vec::new(), Proof::Unknown(why)),
                };
                let proven = proof == Proof::Proven;
                (Kept { rises, proven }, Some(proof))
            }
        };
        let measured = CardCheck {
            what: what.to_string(),
            card: self.card.name.clone(),
            luid: self.card.luid,
            took: started.elapsed(),
            largest_difference: checked.difference,
            rises: kept.rises.clone(),
            proven: kept.proven,
        };
        self.sessions.note(measured.clone());
        match proof {
            None | Some(Proof::Proven) => {}
            Some(Proof::WrongCard { name }) => {
                return Err(self.close(CpuReason::NotProven(format!(
                    "the model ran on {name}, not on the dedicated card"
                ))));
            }
            Some(Proof::Unknown(why)) => self.doubt(addon, what, &why)?,
        }
        let kept_proven = kept.proven;
        lock(&self.sessions.state).kept = kept;
        if let Some(wrong) = checked.wrong {
            return Err(CpuReason::Fallback(wrong));
        }
        if kept_proven {
            self.sessions.proven(Instant::now());
        }
        let rise = measured.rises.iter().find(|r| r.luid == self.card.luid);
        tracing::info!(
            "{what}: {} passed the check in {} ms, largest difference {:.1e}, video memory {}",
            measured.card,
            measured.took.as_millis(),
            measured.largest_difference,
            rise.map_or("unknown".to_string(), ToString::to_string),
        );
        Ok(checked.model)
    }

    /// Nobody can say which card runs the model. That closes the gate, unless
    /// a tester wants to keep the card.
    fn doubt(&mut self, addon: &dyn AddOn, what: &str, why: &str) -> Result<(), CpuReason> {
        let phrase = format!("could not confirm which graphics card ran: {why}");
        if addon.trusts_the_pick() {
            tracing::warn!("{what}: {phrase}; {TRUST_PICK_ENV} keeps the card");
            return Ok(());
        }
        Err(self.close(CpuReason::NotProven(phrase)))
    }

    fn close(&mut self, reason: CpuReason) -> CpuReason {
        *self.decided = Some(Err(reason.clone()));
        reason
    }
}

/// Set to `1` by a tester whose card works and cannot be proven: the card is
/// kept, with a warning. It never keeps a card that is known to be the wrong
/// one. Not for users, so no document names it.
pub(crate) const TRUST_PICK_ENV: &str = "CRYSTALLINE_GPU_TRUST_PICK";

/// The sessions on the card.
#[derive(Default)]
struct Sessions {
    state: Mutex<State>,
    /// One ended.
    ended: Condvar,
}

#[derive(Default)]
struct State {
    /// How many there are, those included that are just starting or ending.
    count: usize,
    /// The ones that can be used.
    usable: Vec<Weak<OnCard>>,
    /// What the first of them showed. It holds until the last one ends.
    kept: Kept,
    checks: Vec<CardCheck>,
    /// The first reading of the memory in this process.
    first_use: Option<Vec<AdapterUse>>,
    /// The note on disk, and what the earlier runs say. Read once.
    note: Option<(CardUse, GpuAllowed)>,
    /// When the card was proven that the living sessions are on.
    proven_since: Option<Instant>,
    /// A model gave the card up while it ran. It holds until the last session
    /// ends, because they all share the device.
    lost: bool,
    /// How often the last session ended.
    emptied: u64,
    /// The process ends, and the note is closed for good.
    left: bool,
}

/// What is known about the card that the plug-in has open.
#[derive(Clone, Default)]
struct Kept {
    rises: Vec<super::proof::Rise>,
    proven: bool,
}

/// Without the note a crash would not be counted, so there is no card.
fn no_note() -> CpuReason {
    CpuReason::Fallback(
        "could not write the file gpu-in-use in the state folder, check that the folder can be \
         written"
            .to_string(),
    )
}

impl Sessions {
    /// Whether earlier runs ended so badly that no card may be used.
    fn ended_badly(&self, addon: &dyn AddOn) -> Result<bool, CpuReason> {
        if lock(&self.state).note.is_none() {
            self.read_note(&addon.state_dir().ok_or_else(no_note)?);
        }
        Ok(matches!(lock(&self.state).note, Some((_, GpuAllowed::No))))
    }

    fn read_note(&self, state_dir: &Path) {
        let version = env!("CARGO_PKG_VERSION");
        lock(&self.state)
            .note
            .get_or_insert_with(|| CardUse::start(state_dir, ADDON_VERSION, version));
    }

    /// Counts a session that is about to start, on disk too.
    fn enter(self: &Arc<Self>) -> Result<Counted, CpuReason> {
        let mut state = lock(&self.state);
        if state.left {
            return Err(CpuReason::Fallback("Crystalline is stopping".to_string()));
        }
        let (note, _) = state.note.as_mut().ok_or_else(no_note)?;
        note.on_session_open().map_err(|error| {
            tracing::warn!("could not write the file gpu-in-use: {error}");
            no_note()
        })?;
        state.count += 1;
        Ok(Counted(self.clone()))
    }

    /// The card gave the right numbers. The note forgets the earlier bad ends
    /// when it closes.
    fn proven(&self, now: Instant) {
        let mut state = lock(&self.state);
        if state.lost {
            return;
        }
        state.proven_since.get_or_insert(now);
        if let Some((note, _)) = &mut state.note {
            note.on_card_proven();
        }
    }

    /// A daemon that runs for months closes the note at its end only, so a
    /// long good run counts too.
    fn healthy(&self, now: Instant) {
        let mut state = lock(&self.state);
        let long = |since| now.saturating_duration_since(since) >= HEALTHY_AFTER;
        if state.left || !state.proven_since.is_some_and(long) {
            return;
        }
        // Without a bad end to forget it writes nothing.
        if let Some((note, _)) = &mut state.note
            && let Err(error) = note.on_healthy()
        {
            tracing::warn!("could not write the file gpu-in-use: {error}");
        }
    }

    fn leave(&self) {
        let mut state = lock(&self.state);
        if !std::mem::replace(&mut state.left, true) {
            for _ in 0..state.count {
                state.close_note();
            }
        }
    }

    /// How much memory each card gives to this process when no model of ours
    /// is there. A driver may free the memory of the last session late, and
    /// that would hide the rise of the next one, so this waits until every
    /// card is close to the first reading of the process, for
    /// [`SETTLE_LIMIT`] at most. The answer is always the last reading, never
    /// the first one again.
    fn settled_use(&self, addon: &dyn AddOn) -> Result<Vec<AdapterUse>, String> {
        let mut now = addon.adapter_use()?;
        let first = lock(&self.state)
            .first_use
            .get_or_insert_with(|| now.clone())
            .clone();
        let mut waited = Duration::ZERO;
        while !is_near(&first, &now) && waited < SETTLE_LIMIT {
            addon.pause(SETTLE_STEP);
            waited += SETTLE_STEP;
            now = addon.adapter_use()?;
        }
        Ok(now)
    }

    /// A session that can be used, when there is one. Waits for those that
    /// are just ending: until they are gone, the plug-in may still have the
    /// card open, and their memory would spoil the next proof.
    fn living(&self) -> Result<Option<Arc<OnCard>>, CpuReason> {
        let state = lock(&self.state);
        if let Some(session) = state.usable.iter().find_map(Weak::upgrade) {
            return Ok(Some(session));
        }
        let (state, _) = self
            .ended
            .wait_timeout_while(state, LEAVE_LIMIT, |state| state.count > 0)
            .unwrap_or_else(PoisonError::into_inner);
        if state.count > 0 {
            return Err(CpuReason::Fallback(
                "the last model did not leave the graphics card in time, restart Crystalline to \
                 try again"
                    .to_string(),
            ));
        }
        Ok(None)
    }

    /// Makes a session, which is counted until after it is gone.
    fn start(
        &self,
        counted: Counted,
        make: impl FnOnce() -> Result<Box<dyn TokenModel>, String>,
    ) -> Result<Arc<OnCard>, String> {
        let session = Arc::new(OnCard {
            session: make()?,
            _counted: counted,
        });
        let mut state = lock(&self.state);
        state.usable.retain(|other| other.strong_count() > 0);
        state.usable.push(Arc::downgrade(&session));
        Ok(session)
    }

    fn note(&self, check: CardCheck) {
        let checks = &mut lock(&self.state).checks;
        checks.retain(|other| other.what != check.what);
        checks.push(check);
    }
}

impl State {
    fn close_note(&mut self) {
        if let Some((note, _)) = &mut self.note
            && let Err(error) = note.on_clean_close()
        {
            tracing::warn!("could not close the note in the file gpu-in-use: {error}");
        }
    }
}

/// A session on the card.
struct OnCard {
    // Dropped in this order: the session is gone when it is not counted any
    // more.
    session: Box<dyn TokenModel>,
    _counted: Counted,
}

impl TokenModel for Arc<OnCard> {
    fn run(
        &self,
        ids: &[i64],
        mask: &[i64],
        token_types: Option<&[i64]>,
        rows: usize,
        len: usize,
    ) -> Result<Output, String> {
        self.session.run(ids, mask, token_types, rows, len)
    }
}

/// One in [`State::count`].
struct Counted(Arc<Sessions>);

impl Drop for Counted {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.count -= 1;
        if !state.left {
            state.close_note();
        }
        if state.count == 0 {
            state.kept = Kept::default();
            state.proven_since = None;
            state.lost = false;
            state.emptied += 1;
            self.0.ended.notify_all();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock, TryLockError};

    use crystalline_core::addon::{Marker, marker_path, read_marker};

    use super::super::card::WEBGPU_PROVIDER;
    use super::*;
    use crate::device::failed_at_runtime;

    /// One run of a [`Recorder`]: ids, mask, rows and length.
    pub(crate) type Run = (Vec<i64>, Vec<i64>, usize, usize);

    /// Whether a model could pass this gate now without waiting.
    pub(crate) fn is_free(gate: &Gate) -> bool {
        !matches!(gate.decided.try_lock(), Err(TryLockError::WouldBlock))
    }

    /// A model that remembers what it was given. Every token's output is its
    /// id and its place in the row, counted from one, so the direction shows
    /// which token it is.
    #[derive(Clone, Default)]
    pub(crate) struct Recorder {
        pub(crate) runs: Arc<Mutex<Vec<Run>>>,
        /// The token types of every run.
        pub(crate) types: Arc<Mutex<Vec<Option<Vec<i64>>>>>,
        /// Answers as a classifier with three labels: two zeros and the id of
        /// the row's first token.
        pub(crate) classifies: bool,
        /// The output is no number any more.
        pub(crate) broken: Arc<AtomicBool>,
        /// The output is this number everywhere, as from a dead card.
        pub(crate) stuck_at: Arc<Mutex<Option<f32>>>,
        /// A gate to look at in every run, and whether it was free.
        pub(crate) gate: Option<&'static LazyLock<Gate>>,
        pub(crate) gate_was_free: Arc<Mutex<Vec<bool>>>,
    }

    impl TokenModel for Recorder {
        fn run(
            &self,
            ids: &[i64],
            mask: &[i64],
            token_types: Option<&[i64]>,
            rows: usize,
            len: usize,
        ) -> Result<Output, String> {
            let run = (ids.to_vec(), mask.to_vec(), rows, len);
            self.runs.lock().unwrap().push(run);
            let types = token_types.map(<[i64]>::to_vec);
            self.types.lock().unwrap().push(types);
            let free = self.gate.map(|gate| is_free(gate));
            self.gate_was_free.lock().unwrap().extend(free);
            if let Some(number) = *self.stuck_at.lock().unwrap() {
                let shape = match self.classifies {
                    true => vec![rows, 3],
                    false => vec![rows, len, 2],
                };
                let count = shape.iter().product();
                return Ok((shape, vec![number; count]));
            }
            if self.classifies {
                let broken = self.broken.load(Ordering::Relaxed);
                let score = |row: &[i64]| if broken { f32::NAN } else { row[0] as f32 };
                let numbers = ids.chunks(len).flat_map(|row| [0.0, 0.0, score(row)]);
                return Ok((vec![rows, 3], numbers.collect()));
            }
            if self.broken.load(Ordering::Relaxed) {
                return Ok((vec![rows, len, 2], vec![f32::NAN; rows * len * 2]));
            }
            let numbers = ids
                .iter()
                .enumerate()
                .flat_map(|(at, id)| [*id as f32, (at % len + 1) as f32])
                .collect();
            Ok((vec![rows, len, 2], numbers))
        }
    }

    /// A session of a [`FakeAddOn`]. Its card has the memory from the first
    /// run until the session is gone.
    struct FakeSession {
        model: Recorder,
        ran: AtomicBool,
        holding: Arc<AtomicUsize>,
    }

    impl TokenModel for FakeSession {
        fn run(
            &self,
            ids: &[i64],
            mask: &[i64],
            token_types: Option<&[i64]>,
            rows: usize,
            len: usize,
        ) -> Result<Output, String> {
            if !self.ran.swap(true, Ordering::SeqCst) {
                self.holding.fetch_add(1, Ordering::SeqCst);
            }
            self.model.run(ids, mask, token_types, rows, len)
        }
    }

    impl Drop for FakeSession {
        fn drop(&mut self) {
            if self.ran.load(Ordering::SeqCst) {
                self.holding.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Which cards show the memory of a model that ran.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Took {
        TheCard,
        AnotherCard,
        Nobody,
        /// The reading fails.
        Unreadable,
    }

    /// An add-on with one good card, on which everything is allowed.
    pub(crate) struct FakeAddOn {
        pub(crate) devices: Vec<ListedDevice>,
        pub(crate) developer_mode: Cell<DeveloperMode>,
        /// What the mode is after it was read once.
        pub(crate) next_developer_mode: Cell<Option<DeveloperMode>>,
        pub(crate) is_the_daemon: bool,
        /// The folder with the note about earlier runs.
        pub(crate) state: tempfile::TempDir,
        /// Why Direct3D 12 does not open the card.
        pub(crate) does_not_open: Option<&'static str>,
        pub(crate) took: Cell<Took>,
        /// How many sessions have run and are there.
        pub(crate) holding: Arc<AtomicUsize>,
        /// Memory in MB that the last session left on the card, and how many
        /// pauses it stays.
        pub(crate) left_behind: Cell<(u64, usize)>,
        pub(crate) trusts: bool,
        /// The question that ends in a panic.
        pub(crate) panics_at: Option<&'static str>,
        pub(crate) model: Recorder,
        /// What runs a model on the CPU, or why nothing does.
        pub(crate) on_cpu: Result<Recorder, &'static str>,
        /// The file of every session on the CPU.
        pub(crate) cpu_sessions: RefCell<Vec<PathBuf>>,
        /// Every question that was asked, in order.
        pub(crate) asked: RefCell<Vec<&'static str>>,
        /// The card and the file of every session.
        pub(crate) sessions: RefCell<Vec<(u64, PathBuf)>>,
    }

    impl Default for FakeAddOn {
        fn default() -> Self {
            FakeAddOn {
                devices: vec![dedicated("Big Card", 7, 8192)],
                developer_mode: Cell::new(DeveloperMode::Off),
                next_developer_mode: Cell::default(),
                is_the_daemon: true,
                state: tempfile::tempdir().unwrap(),
                does_not_open: None,
                took: Cell::new(Took::TheCard),
                holding: Arc::default(),
                left_behind: Cell::default(),
                trusts: false,
                panics_at: None,
                model: Recorder::default(),
                on_cpu: Err("no cpu in this test"),
                cpu_sessions: RefCell::default(),
                asked: RefCell::default(),
                sessions: RefCell::default(),
            }
        }
    }

    impl FakeAddOn {
        /// What the note on disk says.
        pub(crate) fn note(&self) -> Option<Marker> {
            read_marker(self.state.path())
        }

        /// A run before this one that died with a model on the card.
        pub(crate) fn a_run_ends_badly(&self) {
            let version = env!("CARGO_PKG_VERSION");
            let (mut run, _) = CardUse::start(self.state.path(), ADDON_VERSION, version);
            run.on_session_open().unwrap();
        }

        fn ask(&self, question: &'static str) {
            self.asked.borrow_mut().push(question);
            if self.panics_at == Some(question) {
                panic!("no answer to {question}");
            }
        }
    }

    impl AddOn for FakeAddOn {
        fn devices(&self) -> Result<&[ListedDevice], CpuReason> {
            self.ask("devices");
            Ok(&self.devices)
        }
        fn developer_mode(&self) -> DeveloperMode {
            self.ask("developer mode");
            let now = self.developer_mode.get();
            if let Some(next) = self.next_developer_mode.take() {
                self.developer_mode.set(next);
            }
            now
        }
        fn is_the_daemon(&self) -> bool {
            self.is_the_daemon
        }
        fn state_dir(&self) -> Option<PathBuf> {
            self.ask("state folder");
            Some(self.state.path().to_path_buf())
        }
        fn card_opens(&self, card: &Card) -> Result<(), String> {
            self.ask("opens");
            assert_eq!(card.luid, 7);
            self.does_not_open
                .map_or(Ok(()), |why| Err(why.to_string()))
        }
        fn adapter_use(&self) -> Result<Vec<AdapterUse>, String> {
            self.ask("memory");
            let took = self.took.get();
            if took == Took::Unreadable {
                return Err("no answer".to_string());
            }
            let held =
                (self.holding.load(Ordering::SeqCst) as u64 * 400 + self.left_behind.get().0) << 20;
            let card = |luid, name: &str, takes| AdapterUse {
                luid,
                name: name.to_string(),
                software: false,
                local: (1 << 20) + if took == takes { held } else { 0 },
                non_local: 0,
            };
            Ok(vec![
                card(7, "Big Card", Took::TheCard),
                card(8, "Small Card", Took::AnotherCard),
            ])
        }
        fn pause(&self, _: Duration) {
            self.ask("pause");
            let (mb, pauses) = self.left_behind.get();
            let stays = if pauses > 1 { mb } else { 0 };
            self.left_behind.set((stays, pauses.saturating_sub(1)));
        }
        fn trusts_the_pick(&self) -> bool {
            self.trusts
        }
        fn on_cpu(&self, file: &Path) -> Result<Box<dyn TokenModel>, String> {
            self.ask("session on the cpu");
            self.cpu_sessions.borrow_mut().push(file.to_path_buf());
            let model = self.on_cpu.clone()?;
            Ok(Box::new(model))
        }
        fn on_card(&self, card: &Card, file: &Path) -> Result<Box<dyn TokenModel>, String> {
            self.ask("session");
            assert!(self.note().unwrap().open, "the note is on disk before");
            self.sessions
                .borrow_mut()
                .push((card.luid, file.to_path_buf()));
            Ok(Box::new(FakeSession {
                model: self.model.clone(),
                ran: AtomicBool::new(false),
                holding: self.holding.clone(),
            }))
        }
    }

    pub(crate) fn dedicated(name: &str, luid: u64, memory_mb: u64) -> ListedDevice {
        let facts = [
            ("Description", name.to_string()),
            ("Discrete", "1".to_string()),
            ("DxgiHighPerformanceIndex", "0".to_string()),
            ("DxgiVideoMemory", format!("{memory_mb} MB")),
            ("LUID", luid.to_string()),
        ];
        ListedDevice {
            provider: WEBGPU_PROVIDER.to_string(),
            is_gpu: true,
            vendor: "vendor".to_string(),
            facts: facts.map(|(key, value)| (key.to_string(), value)).into(),
            library_path: Some("plugin.dll".to_string()),
        }
    }

    /// The card's number, or the reason. The gate is free again after it.
    fn answer(gate: &Gate, addon: &FakeAddOn, need_mb: u64) -> Result<u64, CpuReason> {
        match gate.open(addon, need_mb) {
            CardGate::Open(open) => Ok(open.card.luid),
            CardGate::Closed(reason) => Err(reason),
        }
    }

    #[test]
    fn the_gate_asks_in_order_and_opens_when_nothing_is_against_it() {
        let addon = FakeAddOn::default();
        assert_eq!(answer(&Gate::new(), &addon, 2048), Ok(7));
        assert_eq!(
            *addon.asked.borrow(),
            ["state folder", "developer mode", "devices"]
        );
    }

    #[test]
    fn two_bad_ends_close_the_gate_first() {
        let addon = FakeAddOn::default();
        addon.a_run_ends_badly();
        assert_eq!(answer(&Gate::new(), &addon, 0), Ok(7));
        addon.a_run_ends_badly();
        addon.asked.take();
        assert_eq!(answer(&Gate::new(), &addon, 0), Err(CpuReason::BadEnds));
        assert_eq!(*addon.asked.borrow(), ["state folder"]);
    }

    /// A command can be stopped with Ctrl-C, and it can run beside the daemon,
    /// whose note is open.
    #[test]
    fn a_process_that_is_not_the_daemon_gets_no_card_and_leaves_the_note_alone() {
        let mut addon = FakeAddOn::default();
        addon.a_run_ends_badly();
        let before = addon.note();
        addon.is_the_daemon = false;
        assert_eq!(answer(&Gate::new(), &addon, 0), Err(CpuReason::OnlyDaemon));
        assert_eq!(*addon.asked.borrow(), ["devices"]);
        assert_eq!(addon.note(), before);
        // Where no card would do, that is the reason.
        addon.devices.clear();
        assert!(matches!(
            answer(&Gate::new(), &addon, 0),
            Err(CpuReason::NoCard(_))
        ));
    }

    #[test]
    fn the_gate_is_closed_without_a_dedicated_card() {
        let addon = FakeAddOn {
            devices: Vec::new(),
            ..FakeAddOn::default()
        };
        assert_eq!(
            answer(&Gate::new(), &addon, 0),
            Err(CpuReason::NoCard("no graphics card was found".to_string()))
        );
    }

    #[test]
    fn the_gate_is_decided_once() {
        let gate = Gate::new();
        assert_eq!(answer(&gate, &FakeAddOn::default(), 0), Ok(7));
        let other = FakeAddOn {
            devices: vec![dedicated("Other Card", 9, 8192)],
            ..FakeAddOn::default()
        };
        assert_eq!(answer(&gate, &other, 0), Ok(7));

        // A closed gate asks nothing any more.
        let gate = Gate::new();
        let none = FakeAddOn {
            devices: Vec::new(),
            ..FakeAddOn::default()
        };
        let closed = answer(&gate, &none, 0);
        assert!(closed.is_err());
        let good = FakeAddOn::default();
        assert_eq!(answer(&gate, &good, 0), closed);
        assert!(good.asked.borrow().is_empty());
    }

    #[test]
    fn the_gate_compares_the_memory_for_each_model() {
        let gate = Gate::new();
        let addon = FakeAddOn {
            devices: vec![dedicated("Small Card", 7, 3000)],
            ..FakeAddOn::default()
        };
        assert_eq!(
            answer(&gate, &addon, 4096),
            Err(CpuReason::NoCard(
                "Small Card has 3000 MB of video memory, 4096 MB are needed".to_string()
            ))
        );
        assert_eq!(answer(&gate, &addon, 2048), Ok(7));
    }

    #[test]
    fn the_gate_reads_developer_mode_again_for_every_model() {
        let gate = Gate::new();
        let addon = FakeAddOn::default();
        assert_eq!(answer(&gate, &addon, 0), Ok(7));
        addon.developer_mode.set(DeveloperMode::On);
        let closed = Err(CpuReason::DeveloperMode(DeveloperModeWhy::On));
        assert_eq!(answer(&gate, &addon, 0), closed);
        // One decision for the process: it does not open again.
        addon.developer_mode.set(DeveloperMode::Off);
        assert_eq!(answer(&gate, &addon, 0), closed);
    }

    #[test]
    fn a_second_model_waits_at_the_gate_until_the_first_one_ran() {
        let gate = Gate::new();
        let first = gate.open(&FakeAddOn::default(), 0);
        assert!(matches!(first, CardGate::Open(_)));
        assert!(!is_free(&gate));
        drop(first);
        assert!(is_free(&gate));
        // A closed gate holds nobody up.
        let closed = gate.open(&FakeAddOn::default(), u64::MAX);
        assert!(matches!(closed, CardGate::Closed(_)));
        assert!(is_free(&gate));
    }

    /// The file has 1.1 GB, and the other model loads in that time.
    #[test]
    fn the_gate_is_free_while_the_file_is_read() {
        use super::super::candidate::{Wanted, candidate};
        let (addon, gate) = (FakeAddOn::default(), Gate::new());
        let seen = Cell::new(None);
        let wanted = Wanted {
            what: "gate test reads",
            need_mb: 0,
            file: || {
                seen.set(Some((is_free(&gate), asked(&addon))));
                Ok(PathBuf::from("model.onnx"))
            },
        };
        let ready = || Ok(&addon as &dyn AddOn);
        let check = |model| {
            Ok(Checked {
                model,
                difference: 0.0,
                wrong: None,
            })
        };
        let found = candidate(wanted, ready, &gate, check).unwrap();
        assert!(!is_free(&gate), "held for the load");
        assert!(found.is_ok());
        let (free, before) = seen.take().unwrap();
        assert!(free);
        assert_eq!(before, ["state folder", "developer mode", "devices"]);
        // What can change is asked after it.
        let after = asked(&addon);
        assert!(after.contains(&"developer mode"), "{after:?}");
        assert_eq!(after.last(), Some(&"opens"));
    }

    #[test]
    fn a_gate_counts_how_often_the_card_became_empty() {
        let (addon, gate) = (FakeAddOn::default(), Gate::new());
        assert_eq!(gate.emptied(), Some(0));
        let model = load("gate test empty", &gate, &addon, 0.0).unwrap();
        let other = load("gate test empty too", &gate, &addon, 0.0).unwrap();
        drop(model);
        assert_eq!(gate.emptied(), Some(0), "one is still there");
        drop(other);
        assert_eq!(gate.emptied(), Some(1));
        let model = load("gate test empty", &gate, &addon, 0.0).unwrap();
        assert_eq!(gate.emptied(), Some(1));
        drop(model);
        assert_eq!(gate.emptied(), Some(2));
        // It asks before a search, which must not wait for a slow disk.
        let looks = lock(&gate.sessions.state);
        assert_eq!(gate.emptied(), None);
        drop(looks);
        gate.leave();
        assert_eq!(gate.emptied(), None);
    }

    /// The next session after a reset of the driver may end the process, and
    /// the next start must then count one bad end more, not the first one.
    #[test]
    fn a_card_that_a_model_gave_up_keeps_the_bad_ends() {
        for loads_again in [false, true] {
            let (addon, gate) = (FakeAddOn::default(), Gate::new());
            addon.a_run_ends_badly();
            let model = load("gate test lost", &gate, &addon, 0.0).unwrap();
            let other = load("gate test lost too", &gate, &addon, 0.0).unwrap();
            assert_eq!(gate.lost(), 0);
            drop(model);
            // A load beside the lost device proves nothing.
            let third = loads_again.then(|| load("gate test beside", &gate, &addon, 0.0).unwrap());
            gate.healthy(Instant::now() + HEALTHY_AFTER * 2);
            drop((other, third));
            let note = addon.note().unwrap();
            assert_eq!((note.bad_ends, note.open), (1, false));

            // A new device is a new chance.
            drop(load("gate test lost", &gate, &addon, 0.0).unwrap());
            assert_eq!(addon.note().unwrap().bad_ends, 0);
        }
    }

    #[test]
    fn a_model_without_token_type_input_gets_none() {
        let names = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        let (ids, mask, types) = ([3, 4], [1, 1], [0, 1]);
        let two = names(&["attention_mask", "input_ids"]);
        assert_eq!(
            lists_for(&two, &ids, &mask, Some(&types)).unwrap(),
            [("attention_mask", &mask[..]), ("input_ids", &ids[..])]
        );
        let three = names(&["input_ids", "token_type_ids", "attention_mask"]);
        assert_eq!(
            lists_for(&three, &ids, &mask, Some(&types)).unwrap()[1],
            ("token_type_ids", &types[..])
        );
        // An input that nobody fills is an error and no guess.
        for (inputs, name) in [(three, "token_type_ids"), (names(&["pixels"]), "pixels")] {
            assert_eq!(
                lists_for(&inputs, &ids, &mask, None).unwrap_err(),
                format!("nothing to give to the model's input {name}")
            );
        }
    }

    /// Cards say a little less than their size. A card for both models takes
    /// both, and a smaller one keeps its memory for the embedding model.
    #[test]
    fn a_small_card_is_kept_for_the_embedding_model() {
        use crate::onnx::card::{CONTRADICTION_CARD_MEMORY_MB, EMBEDDING_CARD_MEMORY_MB};
        for (memory_mb, embedding, contradiction) in [
            (1_990, false, false),
            (3_980, true, false),
            (5_955, true, false),
            (7_956, true, true),
        ] {
            let gate = Gate::new();
            let addon = FakeAddOn {
                devices: vec![dedicated("A Card", 7, memory_mb)],
                ..FakeAddOn::default()
            };
            // The order makes no difference.
            for _ in 0..2 {
                let nli = answer(&gate, &addon, CONTRADICTION_CARD_MEMORY_MB);
                assert_eq!(nli.is_ok(), contradiction, "{memory_mb}: {nli:?}");
                let embeds = answer(&gate, &addon, EMBEDDING_CARD_MEMORY_MB);
                assert_eq!(embeds.is_ok(), embedding, "{memory_mb}: {embeds:?}");
            }
        }
    }

    /// Loads a model through the gate the way `candidate.rs` does, and runs
    /// it once. The numbers are off by `difference`, and more than 1 is wrong.
    pub(crate) fn load(
        what: &str,
        gate: &Gate,
        addon: &FakeAddOn,
        difference: f32,
    ) -> Result<Box<dyn TokenModel>, CpuReason> {
        let open = match gate.open(addon, 0) {
            CardGate::Open(open) => open.ask_again(addon)?,
            CardGate::Closed(reason) => return Err(reason),
        };
        open.load(addon, what, Path::new("model.onnx"), |model| {
            addon.ask("check");
            model
                .run(&[3], &[1], None, 1, 1)
                .map_err(IndexError::Embedding)?;
            Ok(Checked {
                model,
                difference,
                wrong: (difference > 1.0).then(|| format!("webgpu is off by {difference}")),
            })
        })
    }

    /// The questions since the last call.
    fn asked(addon: &FakeAddOn) -> Vec<&'static str> {
        addon.asked.take()
    }

    const BEFORE_A_SESSION: [&str; 5] = [
        "state folder",
        "developer mode",
        "devices",
        "developer mode",
        "opens",
    ];

    #[test]
    fn the_memory_is_read_directly_before_the_session_and_after_the_check() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        let model = load("gpu test order", &gate, &addon, 0.5);
        assert!(model.is_ok());
        let asked = asked(&addon);
        assert_eq!(asked[..5], BEFORE_A_SESSION);
        assert_eq!(asked[5..], ["memory", "session", "check", "memory"]);
        let checks = gate.checks();
        let [check] = &checks[..] else {
            panic!("{checks:?}")
        };
        assert_eq!((&*check.what, &*check.card), ("gpu test order", "Big Card"));
        assert_eq!(check.largest_difference, 0.5);
        assert!(check.proven);
        let rises: Vec<String> = check.rises.iter().map(ToString::to_string).collect();
        assert_eq!(rises, ["Big Card +400 MB", "Small Card +0 MB"]);
    }

    #[test]
    fn a_card_that_direct3d_does_not_open_gets_no_session_and_closes_the_gate() {
        let gate = Gate::new();
        let mut addon = FakeAddOn {
            does_not_open: Some("D3D12CreateDevice failed with 0x887A0004"),
            ..FakeAddOn::default()
        };
        for _ in 0..2 {
            assert_eq!(
                load("gpu test opens", &gate, &addon, 0.0)
                    .err()
                    .unwrap()
                    .to_string(),
                "fallback: Windows cannot open the graphics card with Direct3D 12: \
                 D3D12CreateDevice failed with 0x887A0004. A newer graphics driver may help."
            );
            addon.does_not_open = None;
        }
        assert!(addon.sessions.borrow().is_empty());
    }

    #[test]
    fn a_card_that_is_not_proven_closes_the_gate_for_every_model() {
        for (took, why, sessions) in [
            (
                Took::AnotherCard,
                "the model ran on Small Card, not on the dedicated card",
                1,
            ),
            (
                Took::Nobody,
                "could not confirm which graphics card ran: no card took 128 MB during the \
                 load (Big Card +0 MB, Small Card +0 MB)",
                1,
            ),
            (
                Took::Unreadable,
                "could not confirm which graphics card ran: no answer",
                0,
            ),
        ] {
            let (gate, addon) = (Gate::new(), FakeAddOn::default());
            addon.took.set(took);
            let refused = load("gpu test unproven", &gate, &addon, 0.0).err().unwrap();
            assert_eq!(refused, CpuReason::NotProven(why.to_string()));
            assert_eq!(addon.holding.load(Ordering::SeqCst), 0, "the model is gone");
            // Another model does not ask, also when the card would do now.
            addon.took.set(Took::TheCard);
            asked(&addon);
            let other = load("gpu test unproven too", &gate, &addon, 0.0);
            assert_eq!(other.err().unwrap(), refused);
            assert!(asked(&addon).is_empty());
            assert_eq!(addon.sessions.borrow().len(), sessions);
        }
    }

    #[test]
    fn a_wrong_card_is_never_trusted_even_with_the_switch() {
        let (gate, mut addon) = (Gate::new(), FakeAddOn::default());
        addon.trusts = true;
        for took in [Took::Nobody, Took::Unreadable] {
            addon.took.set(took);
            assert!(load("gpu test trust", &gate, &addon, 0.0).is_ok());
            assert!(!gate.checks()[0].proven);
        }
        addon.took.set(Took::AnotherCard);
        assert!(matches!(
            load("gpu test trust", &gate, &addon, 0.0),
            Err(CpuReason::NotProven(why)) if why.contains("Small Card")
        ));
    }

    /// A proof holds as long as one session is there without a break.
    #[test]
    fn the_second_model_does_not_prove_again_until_the_last_one_is_gone() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        let memory_reads = |what: &str| {
            asked(&addon);
            let model = load(what, &gate, &addon, 0.0).unwrap();
            let reads = asked(&addon).iter().filter(|q| **q == "memory").count();
            (model, reads)
        };
        let (first, reads) = memory_reads("gpu test one");
        assert_eq!(reads, 2);
        let (second, reads) = memory_reads("gpu test two");
        assert_eq!(reads, 0);
        // The first one goes, and the second one keeps the card open.
        drop(first);
        let (third, reads) = memory_reads("gpu test one");
        assert_eq!(reads, 0);
        assert!(gate.checks().iter().all(|check| check.proven));
        assert_eq!(gate.checks().len(), 2);
        drop((second, third));
        let (_fourth, reads) = memory_reads("gpu test one");
        assert_eq!(reads, 2);
    }

    /// The plug-in picks a card again when the last session is gone, and this
    /// time it takes another one.
    #[test]
    fn a_card_that_was_proven_once_can_be_the_wrong_one_later() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        drop(load("gpu test later", &gate, &addon, 0.0).unwrap());
        addon.took.set(Took::AnotherCard);
        assert!(matches!(
            load("gpu test later", &gate, &addon, 0.0),
            Err(CpuReason::NotProven(_))
        ));
    }

    /// The memory of a session that is just ending would spoil the next
    /// reading.
    #[test]
    fn a_load_waits_for_a_session_that_is_just_ending() {
        /// Its drop waits for the message and then says that it is done.
        struct SlowModel(Mutex<std::sync::mpsc::Receiver<()>>, Arc<AtomicBool>);
        impl TokenModel for SlowModel {
            fn run(
                &self,
                _: &[i64],
                _: &[i64],
                _: Option<&[i64]>,
                _: usize,
                _: usize,
            ) -> Result<Output, String> {
                Err("never runs".to_string())
            }
        }
        impl Drop for SlowModel {
            fn drop(&mut self) {
                lock(&self.0).recv().unwrap();
                self.1.store(true, Ordering::SeqCst);
            }
        }
        let sessions = Arc::<Sessions>::default();
        let (go, wait) = std::sync::mpsc::channel();
        let gone = Arc::new(AtomicBool::new(false));
        let slow = SlowModel(Mutex::new(wait), gone.clone());
        let state = tempfile::tempdir().unwrap();
        lock(&sessions.state).note = Some(CardUse::start(state.path(), "a", "c"));
        let counted = sessions.enter().unwrap();
        let model = sessions.start(counted, || Ok(Box::new(slow))).unwrap();
        let ending = std::thread::spawn(move || drop(model));
        while lock(&sessions.state).usable[0].strong_count() > 0 {
            std::thread::yield_now();
        }
        let waiting = {
            let sessions = sessions.clone();
            std::thread::spawn(move || {
                let free = sessions.living().unwrap().is_none();
                (free, gone.load(Ordering::SeqCst))
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        go.send(()).unwrap();
        assert_eq!(waiting.join().unwrap(), (true, true));
        ending.join().unwrap();
    }

    #[test]
    fn a_model_that_fails_the_check_stays_off_the_card_until_a_restart() {
        const WRONG: &str = "gpu test wrong";
        let (gate, mut addon) = (Gate::new(), FakeAddOn::default());
        assert_eq!(
            load(WRONG, &gate, &addon, 2.5).err().unwrap(),
            CpuReason::Fallback("webgpu is off by 2.5".to_string())
        );
        assert_eq!(
            failed_at_runtime(WRONG).as_deref(),
            Some("webgpu is off by 2.5")
        );
        assert_eq!(gate.checks()[0].largest_difference, 2.5);

        const PANICS: &str = "gpu test panics";
        addon.panics_at = Some("check");
        let why = "webgpu panicked: no answer to check";
        assert_eq!(
            load(PANICS, &gate, &addon, 0.0).err().unwrap(),
            CpuReason::Fallback(why.to_string())
        );
        assert_eq!(failed_at_runtime(PANICS).as_deref(), Some(why));
        assert_eq!(lock(&gate.sessions.state).count, 0);
        // The card is still good for another model.
        addon.panics_at = None;
        assert!(load("gpu test good", &gate, &addon, 0.0).is_ok());
    }

    /// The answer from before the panic stays, and nobody waits forever.
    #[test]
    fn a_panic_while_asking_again_leaves_the_gate_free() {
        let gate = Gate::new();
        let mut addon = FakeAddOn::default();
        let CardGate::Open(open) = gate.open(&addon, 0) else {
            panic!("the gate is open")
        };
        addon.panics_at = Some("opens");
        let asked_again = catch_unwind(AssertUnwindSafe(|| open.ask_again(&addon).is_ok()));
        assert!(asked_again.is_err());
        assert!(is_free(&gate));
        addon.panics_at = None;
        assert_eq!(answer(&gate, &addon, 0), Ok(7));
        assert!(addon.sessions.borrow().is_empty());
    }

    /// That the note is there before the session starts is checked in every
    /// `on_card` of the stand-in.
    #[test]
    fn the_note_is_open_as_long_as_a_model_is_on_the_card() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        addon.a_run_ends_badly();
        let note = || addon.note().map(|note| (note.bad_ends, note.open));
        let first = load("gpu test note one", &gate, &addon, 0.0).unwrap();
        assert_eq!(note(), Some((1, true)));
        let second = load("gpu test note two", &gate, &addon, 0.0).unwrap();
        drop(first);
        assert_eq!(note(), Some((1, true)));
        drop(second);
        // The card was proven, so the earlier bad end is forgotten.
        assert_eq!(note(), Some((0, false)));
    }

    #[test]
    fn a_run_without_a_proven_card_keeps_the_bad_ends() {
        for (took, difference) in [(Took::Nobody, 0.0), (Took::TheCard, 2.0)] {
            let (gate, addon) = (Gate::new(), FakeAddOn::default());
            addon.a_run_ends_badly();
            addon.took.set(took);
            assert!(load("gpu test keeps", &gate, &addon, difference).is_err());
            let note = addon.note().unwrap();
            assert_eq!((note.bad_ends, note.open), (1, false));
        }
    }

    /// The daemon ends with its models still loaded.
    #[test]
    fn a_clean_stop_closes_the_note_with_models_on_the_card() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        let first = load("gpu test stop one", &gate, &addon, 0.0).unwrap();
        let second = load("gpu test stop two", &gate, &addon, 0.0).unwrap();
        assert!(addon.note().unwrap().open);
        gate.leave();
        assert!(!addon.note().unwrap().open);
        // Nothing opens it again on the way out.
        let late = load("gpu test stop three", &gate, &addon, 0.0);
        assert_eq!(
            late.err().unwrap().to_string(),
            "fallback: Crystalline is stopping"
        );
        // It was written once. What stands there now is not ours.
        let note = marker_path(addon.state.path());
        std::fs::write(&note, "a successor's").unwrap();
        drop((first, second));
        gate.leave();
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "a successor's");
        assert_eq!(addon.sessions.borrow().len(), 2);
    }

    #[test]
    fn a_day_on_a_proven_card_forgets_the_bad_ends() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        addon.a_run_ends_badly();
        let note = || addon.note().map(|note| (note.bad_ends, note.open));
        let first = load("gpu test day one", &gate, &addon, 0.0).unwrap();
        let since = Instant::now();
        std::thread::sleep(Duration::from_millis(20));
        // Another model does not start the day again.
        let second = load("gpu test day two", &gate, &addon, 0.0).unwrap();
        gate.healthy(since + HEALTHY_AFTER - Duration::from_secs(60));
        assert_eq!(note(), Some((1, true)));
        gate.healthy(since + HEALTHY_AFTER);
        assert_eq!(note(), Some((0, true)));
        drop((first, second));
    }

    #[test]
    fn a_day_counts_only_without_a_break_and_before_the_stop() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        drop(load("gpu test break", &gate, &addon, 0.0).unwrap());
        assert_eq!(lock(&gate.sessions.state).proven_since, None);

        // With a bad end to forget, or there would be nothing to write.
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        addon.a_run_ends_badly();
        let model = load("gpu test break", &gate, &addon, 0.0).unwrap();
        gate.leave();
        std::fs::write(marker_path(addon.state.path()), "a successor's").unwrap();
        gate.healthy(Instant::now() + HEALTHY_AFTER * 2);
        assert_eq!(addon.note(), None, "not written again");
        drop(model);
    }

    /// Without the note there is no session, and a later load asks again.
    #[test]
    fn a_note_that_cannot_be_written_keeps_the_model_off_the_card_for_now() {
        const WHAT: &str = "gpu test no note";
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        let note = marker_path(addon.state.path());
        std::fs::create_dir(&note).unwrap();
        std::fs::write(note.join("in-the-way"), "").unwrap();
        assert_eq!(
            load(WHAT, &gate, &addon, 0.0).err().unwrap().to_string(),
            "fallback: could not write the file gpu-in-use in the state folder, check that the \
             folder can be written"
        );
        assert!(addon.sessions.borrow().is_empty());
        assert_eq!(failed_at_runtime(WHAT), None);
        std::fs::remove_dir_all(&note).unwrap();
        assert!(load(WHAT, &gate, &addon, 0.0).is_ok());
    }

    /// A driver that frees the memory of the last session late.
    #[test]
    fn a_later_proof_waits_until_the_memory_of_the_last_session_is_back() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        drop(load("gpu test late", &gate, &addon, 0.0).unwrap());
        asked(&addon);
        addon.left_behind.set((400, 3));
        let model = load("gpu test late", &gate, &addon, 0.0);
        assert!(model.is_ok());
        let pauses = asked(&addon).iter().filter(|q| **q == "pause").count();
        assert_eq!(pauses, 3);
        assert!(gate.checks()[0].proven);
    }

    /// The memory never comes back, for example because something else has it.
    /// The proof then starts from what is used now.
    #[test]
    fn a_proof_after_the_wait_starts_from_the_last_reading() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        drop(load("gpu test never", &gate, &addon, 0.0).unwrap());
        asked(&addon);
        addon.left_behind.set((300, usize::MAX));
        let model = load("gpu test never", &gate, &addon, 0.0);
        assert!(model.is_ok());
        let pauses = asked(&addon).iter().filter(|q| **q == "pause").count();
        assert_eq!(pauses, 20, "two seconds");
        assert_eq!(gate.checks()[0].rises[0].to_string(), "Big Card +400 MB");
    }

    #[test]
    fn a_little_more_memory_than_at_first_needs_no_wait() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        drop(load("gpu test little", &gate, &addon, 0.0).unwrap());
        for (mb, waits) in [(64, false), (65, true)] {
            asked(&addon);
            addon.left_behind.set((mb, 1));
            drop(load("gpu test little", &gate, &addon, 0.0).unwrap());
            assert_eq!(asked(&addon).contains(&"pause"), waits, "{mb} MB");
        }
    }
}

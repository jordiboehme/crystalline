//! The one gate in front of a graphics card, for every local model.
//!
//! The first session on a card can end the process, and it picks the card for
//! the ones after it: the plug-in asks for a card once and ignores the device
//! that a session names. It forgets the card when its last session ends, and
//! the next session picks again. So one decision about the card holds for the
//! whole process, but the proof that the plug-in took that card holds only
//! without a break: as long as at least one session lives. And as long as a
//! model may be the first one, no other passes the gate.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use super::card::{Card, CardChoice, ListedDevice, choose_card};
use super::guard::DeveloperMode;
use super::proof::{AdapterUse, CardCheck, Proof, prove_card, rises};
use crate::device::{CpuReason, DeveloperModeWhy, one_line, panic_text, remember_runtime_failure};
use crate::error::IndexError;

/// How long a load waits for a session that is just ending. It frees memory
/// and takes far less.
const LEAVE_LIMIT: Duration = Duration::from_secs(20);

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

/// What a load needs from the add-on. The loaded runtime is the real one, and
/// a test's own shows which questions are asked, in which order.
pub(crate) trait AddOn {
    /// Every device the add-on lists.
    fn devices(&self) -> &[ListedDevice];
    /// Whether Windows Developer Mode is on, read at every call.
    fn developer_mode(&self) -> DeveloperMode;
    /// Whether earlier runs ended so badly that no card may be used.
    fn ended_badly(&self) -> bool;
    /// Whether Direct3D 12 would open this card. Nothing is opened.
    fn card_opens(&self, card: &Card) -> Result<(), String>;
    /// How much memory of each card this process uses now.
    fn adapter_use(&self) -> Result<Vec<AdapterUse>, String>;
    /// Whether a tester keeps a card that nothing proved.
    fn trusts_the_pick(&self) -> bool;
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
            Some(Ok(card)) => decide(addon, Some(card)),
            None => decide(addon, None),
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

    /// What the last load of each model on the card measured.
    #[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere", test))]
    pub(crate) fn checks(&self) -> Vec<CardCheck> {
        lock(&self.sessions.state).checks.clone()
    }
}

fn decide(addon: &dyn AddOn, earlier: Option<Card>) -> Result<Card, CpuReason> {
    if addon.ended_badly() {
        return Err(CpuReason::BadEnds);
    }
    match addon.developer_mode() {
        DeveloperMode::Off => {}
        DeveloperMode::On => return Err(CpuReason::DeveloperMode(DeveloperModeWhy::On)),
        DeveloperMode::Unknown => {
            return Err(CpuReason::DeveloperMode(DeveloperModeWhy::Unknown));
        }
    }
    match earlier {
        Some(card) => Ok(card),
        // The memory is no part of the decision that stays.
        None => match choose_card(addon.devices(), 0) {
            CardChoice::Card(card) => Ok(card),
            CardChoice::None(why) => Err(CpuReason::NoCard(why.to_string())),
        },
    }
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
        let decision = decide(addon, Some(self.card.clone())).and_then(|card| {
            addon.card_opens(&card).map(|()| card).map_err(|why| {
                CpuReason::Fallback(format!(
                    "Windows cannot open the graphics card with Direct3D 12: {why}"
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
    /// keeps this one model off the card until the process ends.
    pub(crate) fn load<T>(
        self,
        addon: &dyn AddOn,
        what: &str,
        file: &Path,
        check: impl FnOnce(Box<dyn TokenModel>) -> Result<Checked<T>, IndexError>,
    ) -> Result<T, CpuReason> {
        let attempt = AssertUnwindSafe(|| self.load_and_prove(addon, what, file, check));
        let loaded = catch_unwind(attempt).unwrap_or_else(|payload| {
            Err(CpuReason::Fallback(format!(
                "webgpu panicked: {}",
                panic_text(payload.as_ref())
            )))
        });
        if let Err(CpuReason::Fallback(why)) = &loaded {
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
    ) -> Result<T, CpuReason> {
        let started = Instant::now();
        // Kept until the new session is there, so the plug-in cannot forget
        // the card in between.
        let earlier = self.sessions.living()?;
        let before = match &earlier {
            Some(_) => None,
            None => Some(addon.adapter_use()),
        };
        if let Some(Err(why)) = &before {
            // Nothing could prove the card afterwards.
            self.doubt(addon, what, why)?;
        }

        let session = self
            .sessions
            .start(|| addon.on_card(&self.card, file))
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
        lock(&self.sessions.state).kept = kept;
        if let Some(wrong) = checked.wrong {
            return Err(CpuReason::Fallback(wrong));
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
}

/// What is known about the card that the plug-in has open.
#[derive(Clone, Default)]
struct Kept {
    rises: Vec<super::proof::Rise>,
    proven: bool,
}

impl Sessions {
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
                "the last model did not leave the graphics card in time".to_string(),
            ));
        }
        Ok(None)
    }

    /// Makes a session and counts it from before it exists until after it is
    /// gone.
    fn start(
        self: &Arc<Self>,
        make: impl FnOnce() -> Result<Box<dyn TokenModel>, String>,
    ) -> Result<Arc<OnCard>, String> {
        lock(&self.state).count += 1;
        let counted = Counted(self.clone());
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
        if state.count == 0 {
            state.kept = Kept::default();
            self.0.ended.notify_all();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock, TryLockError};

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
        /// The output is no number any more.
        pub(crate) broken: Arc<AtomicBool>,
        /// A gate to look at in every run, and whether it was free.
        pub(crate) gate: Option<&'static LazyLock<Gate>>,
        pub(crate) gate_was_free: Arc<Mutex<Vec<bool>>>,
    }

    impl TokenModel for Recorder {
        fn run(
            &self,
            ids: &[i64],
            mask: &[i64],
            _token_types: Option<&[i64]>,
            rows: usize,
            len: usize,
        ) -> Result<Output, String> {
            let run = (ids.to_vec(), mask.to_vec(), rows, len);
            self.runs.lock().unwrap().push(run);
            let free = self.gate.map(|gate| is_free(gate));
            self.gate_was_free.lock().unwrap().extend(free);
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
        pub(crate) ended_badly: bool,
        /// Why Direct3D 12 does not open the card.
        pub(crate) does_not_open: Option<&'static str>,
        pub(crate) took: Cell<Took>,
        /// How many sessions have run and are there.
        pub(crate) holding: Arc<AtomicUsize>,
        pub(crate) trusts: bool,
        /// The question that ends in a panic.
        pub(crate) panics_at: Option<&'static str>,
        pub(crate) model: Recorder,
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
                ended_badly: false,
                does_not_open: None,
                took: Cell::new(Took::TheCard),
                holding: Arc::default(),
                trusts: false,
                panics_at: None,
                model: Recorder::default(),
                asked: RefCell::default(),
                sessions: RefCell::default(),
            }
        }
    }

    impl FakeAddOn {
        fn ask(&self, question: &'static str) {
            self.asked.borrow_mut().push(question);
            if self.panics_at == Some(question) {
                panic!("no answer to {question}");
            }
        }
    }

    impl AddOn for FakeAddOn {
        fn devices(&self) -> &[ListedDevice] {
            self.ask("devices");
            &self.devices
        }
        fn developer_mode(&self) -> DeveloperMode {
            self.ask("developer mode");
            let now = self.developer_mode.get();
            if let Some(next) = self.next_developer_mode.take() {
                self.developer_mode.set(next);
            }
            now
        }
        fn ended_badly(&self) -> bool {
            self.ask("bad ends");
            self.ended_badly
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
            let held = self.holding.load(Ordering::SeqCst) as u64 * (400 << 20);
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
        fn trusts_the_pick(&self) -> bool {
            self.trusts
        }
        fn on_card(&self, card: &Card, file: &Path) -> Result<Box<dyn TokenModel>, String> {
            self.ask("session");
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
            ["bad ends", "developer mode", "devices"]
        );
    }

    #[test]
    fn two_bad_ends_close_the_gate_first() {
        let addon = FakeAddOn {
            ended_badly: true,
            ..FakeAddOn::default()
        };
        assert_eq!(answer(&Gate::new(), &addon, 0), Err(CpuReason::BadEnds));
        assert_eq!(*addon.asked.borrow(), ["bad ends"]);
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

    /// Loads a model through the gate the way `embed/local.rs` does, and runs
    /// it once. The numbers are off by `difference`, and more than 1 is wrong.
    fn load(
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

    const BEFORE_A_SESSION: [&str; 6] = [
        "bad ends",
        "developer mode",
        "devices",
        "bad ends",
        "developer mode",
        "opens",
    ];

    #[test]
    fn the_memory_is_read_directly_before_the_session_and_after_the_check() {
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
        let model = load("gpu test order", &gate, &addon, 0.5);
        assert!(model.is_ok());
        let asked = asked(&addon);
        assert_eq!(asked[..6], BEFORE_A_SESSION);
        assert_eq!(asked[6..], ["memory", "session", "check", "memory"]);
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
                 D3D12CreateDevice failed with 0x887A0004"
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
        let model = sessions.start(|| Ok(Box::new(slow))).unwrap();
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
        let (gate, addon) = (Gate::new(), FakeAddOn::default());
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
        let addon_that_panics = FakeAddOn {
            panics_at: Some("check"),
            ..FakeAddOn::default()
        };
        let why = "webgpu panicked: no answer to check";
        assert_eq!(
            load(PANICS, &gate, &addon_that_panics, 0.0).err().unwrap(),
            CpuReason::Fallback(why.to_string())
        );
        assert_eq!(failed_at_runtime(PANICS).as_deref(), Some(why));
        assert_eq!(lock(&gate.sessions.state).count, 0);
        // The card is still good for another model.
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
}

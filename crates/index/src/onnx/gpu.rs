//! The one gate in front of a graphics card, for every local model.
//!
//! The first session on a card can end the process, and it picks the card for
//! all later ones: the plug-in asks for a card once and ignores the device
//! that a session names. So one decision holds for the whole process, and as
//! long as a model may be the first one, no other passes the gate.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::card::{Card, CardChoice, ListedDevice, choose_card};
use super::guard::DeveloperMode;
use crate::device::{CpuReason, DeveloperModeWhy};

/// Whether this build can prove after a load which card ran the model. The
/// plug-in does not say it. While this is `false` the gate never opens, so no
/// session on a card is ever made: a card is not used on a guess.
pub(crate) const CARD_CAN_BE_PROVEN: bool = false;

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
    /// Whether a load can be checked for the card it ran on.
    fn can_prove_the_card(&self) -> bool;
    /// Loads a model on this card. Only for a card from an open gate.
    fn on_card(&self, card: &Card, file: &Path) -> Result<Box<dyn TokenModel>, String>;
}

/// The answer of [`Gate::open`].
pub(crate) enum CardGate<'a> {
    Open(OpenGate<'a>),
    Closed(CpuReason),
}

/// The card a model may use. No other model passes the gate before this is
/// dropped, so keep it until the model ran for the first time.
pub(crate) struct OpenGate<'a> {
    pub(crate) card: Card,
    decided: MutexGuard<'a, Option<Result<Card, CpuReason>>>,
}

impl OpenGate<'_> {
    /// Asks again for what can change and would end the process. For a caller
    /// that did something else after [`Gate::open`]. Make the session directly
    /// after this.
    pub(crate) fn ask_again(mut self, addon: &dyn AddOn) -> Result<Self, CpuReason> {
        let decision = decide(addon, Some(self.card.clone()));
        *self.decided = Some(decision.clone());
        decision.map(|_| self)
    }
}

/// The gate, with the decision once there is one.
pub(crate) struct Gate(Mutex<Option<Result<Card, CpuReason>>>);

/// The gate of this process.
#[cfg(any(all(windows, target_arch = "x86_64"), feature = "onnx-anywhere"))]
pub(crate) static CARD_GATE: Gate = Gate::new();

impl Gate {
    pub(crate) const fn new() -> Gate {
        Gate(Mutex::new(None))
    }

    /// Asks for the card for a model that needs `need_mb` of video memory.
    ///
    /// The first answer about the card stays, whatever a later device list
    /// says; only the memory is compared for each model. What would end the
    /// process is asked again each time, because the plug-in opens the card
    /// anew when a session starts and no other one is left. Once that closed
    /// the gate, it stays closed. Make the session directly after this, or
    /// after [`OpenGate::ask_again`].
    ///
    /// Waits while another model has the gate open, so never call it on an
    /// async thread.
    pub(crate) fn open(&self, addon: &dyn AddOn, need_mb: u64) -> CardGate<'_> {
        let mut decided = self.0.lock().unwrap_or_else(PoisonError::into_inner);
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
            Ok(()) => CardGate::Open(OpenGate { card, decided }),
            Err(why) => CardGate::Closed(CpuReason::NoCard(why.to_string())),
        }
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
    let card = match earlier {
        Some(card) => card,
        // The memory is no part of the decision that stays.
        None => match choose_card(addon.devices(), 0) {
            CardChoice::Card(card) => card,
            CardChoice::None(why) => return Err(CpuReason::NoCard(why.to_string())),
        },
    };
    if !addon.can_prove_the_card() {
        return Err(CpuReason::NotProven(
            "could not confirm which graphics card ran: this version cannot check it".to_string(),
        ));
    }
    Ok(card)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, TryLockError};

    use super::super::card::WEBGPU_PROVIDER;
    use super::*;

    /// One run of a [`Recorder`]: ids, mask, rows and length.
    pub(crate) type Run = (Vec<i64>, Vec<i64>, usize, usize);

    /// Whether a model could pass this gate now without waiting.
    pub(crate) fn is_free(gate: &Gate) -> bool {
        !matches!(gate.0.try_lock(), Err(TryLockError::WouldBlock))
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
        pub(crate) gate: Option<&'static Gate>,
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
            let free = self.gate.map(is_free);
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

    /// An add-on with one good card, on which everything is allowed.
    pub(crate) struct FakeAddOn {
        pub(crate) devices: Vec<ListedDevice>,
        pub(crate) developer_mode: Cell<DeveloperMode>,
        /// What the mode is after it was read once.
        pub(crate) next_developer_mode: Cell<Option<DeveloperMode>>,
        pub(crate) ended_badly: bool,
        pub(crate) can_prove: bool,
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
                can_prove: true,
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
        fn can_prove_the_card(&self) -> bool {
            self.ask("proof");
            self.can_prove
        }
        fn on_card(&self, card: &Card, file: &Path) -> Result<Box<dyn TokenModel>, String> {
            self.ask("session");
            self.sessions
                .borrow_mut()
                .push((card.luid, file.to_path_buf()));
            Ok(Box::new(self.model.clone()))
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
            ["bad ends", "developer mode", "devices", "proof"]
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

    /// When the proof exists this test changes with [`CARD_CAN_BE_PROVEN`].
    #[test]
    fn the_gate_never_opens_as_long_as_nothing_can_prove_the_card() {
        let addon = FakeAddOn {
            can_prove: CARD_CAN_BE_PROVEN,
            ..FakeAddOn::default()
        };
        assert_eq!(
            answer(&Gate::new(), &addon, 0),
            Err(CpuReason::NotProven(
                "could not confirm which graphics card ran: this version cannot check it"
                    .to_string()
            ))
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
}

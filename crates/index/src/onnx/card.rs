//! Which graphics card runs the models, decided from ONNX Runtime's device
//! list. The rule takes a card only when it is dedicated, because an
//! integrated one was slower than the CPU, and only when Windows puts it
//! first for high performance, because that is the one the plug-in takes
//! whatever card a session names.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

/// The plug-in's name in the device list.
pub const WEBGPU_PROVIDER: &str = "WebGpuExecutionProvider";

/// The video memory a card must have for the embedding model, in megabytes.
pub const EMBEDDING_CARD_MEMORY_MB: u64 = 2048;

/// The video memory the contradiction model takes for itself, in megabytes.
/// Its file is 1,116 MB of numbers, all of which go on the card. With candle
/// it was measured at 1.8 GB loaded and 3.2 GB while it scored 16 of the
/// longest pairs at once, eight times what one pass on a card holds. The rest
/// is for the screen and for a runtime that keeps its buffers.
const CONTRADICTION_MODEL_MEMORY_MB: u64 = 4096;

/// The video memory a card must have for the contradiction model, in
/// megabytes: its own and that of the embedding model beside it. Every search
/// needs the embedding model, so its part stays free whichever model loads
/// first. A card of 4 or 6 GB runs the embedding model alone, also one that
/// reports its full 6144 MB, so it must be 1 MB more.
pub const CONTRADICTION_CARD_MEMORY_MB: u64 =
    EMBEDDING_CARD_MEMORY_MB + CONTRADICTION_MODEL_MEMORY_MB + 1;

/// One device of the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedDevice {
    /// What runs models on it, for example [`WEBGPU_PROVIDER`].
    pub provider: String,
    /// Whether it is a graphics card.
    pub is_gpu: bool,
    /// Its manufacturer.
    pub vendor: String,
    /// What ONNX Runtime says about it, by its own keys.
    pub facts: BTreeMap<String, String>,
    /// The file of the plug-in that lists it; `None` for what the library
    /// itself can run models on.
    pub library_path: Option<String>,
}

/// The card that may run a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// Its name.
    pub name: String,
    /// Its number on this machine until the next restart.
    pub luid: u64,
    /// Its own memory; `None` when the list does not say it readably.
    pub video_memory_mb: Option<u64>,
}

/// What [`choose_card`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardChoice {
    Card(Card),
    None(NoCard),
}

/// Why no card was chosen. The text reads on after "no dedicated card: ".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoCard {
    /// The plug-in lists no graphics card.
    NoDevice,
    /// No card in the list is a dedicated one.
    OnlyIntegrated { name: String },
    /// The plug-in would take another card than this dedicated one.
    NotFirstChoice { name: String },
    /// The model does not fit.
    TooLittleMemory {
        name: String,
        have_mb: u64,
        need_mb: u64,
    },
    /// The list does not identify the card, so nobody could check later that
    /// it was the one that ran.
    NoLuid { name: String },
}

impl fmt::Display for NoCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoCard::NoDevice => f.write_str("no graphics card was found"),
            NoCard::OnlyIntegrated { name } => write!(f, "{name} is integrated"),
            NoCard::NotFirstChoice { name } => write!(
                f,
                "{name} is not the first choice of Windows for high performance"
            ),
            NoCard::TooLittleMemory {
                name,
                have_mb,
                need_mb,
            } => write!(
                f,
                "{name} has {have_mb} MB of video memory, {need_mb} MB are needed"
            ),
            NoCard::NoLuid { name } => write!(f, "{name} has no adapter number"),
        }
    }
}

impl Card {
    /// Whether a model that needs `need_mb` of video memory fits. A card whose
    /// list entry does not say its memory counts as large enough.
    pub fn fits(&self, need_mb: u64) -> Result<(), NoCard> {
        match self.video_memory_mb {
            Some(have_mb) if have_mb < need_mb => Err(NoCard::TooLittleMemory {
                name: self.name.clone(),
                have_mb,
                need_mb,
            }),
            _ => Ok(()),
        }
    }
}

impl ListedDevice {
    /// Whether it is a graphics card of the plug-in. Some builds of the
    /// library have a provider of the same name built in, which ends the
    /// process where the plug-in returns an error.
    pub fn is_card(&self) -> bool {
        self.is_gpu && self.provider == WEBGPU_PROVIDER && self.library_path.is_some()
    }

    /// The number that identifies a card, when the list has one.
    pub fn luid(&self) -> Option<u64> {
        self.fact("LUID")?.parse().ok()
    }

    fn fact(&self, key: &str) -> Option<&str> {
        self.facts.get(key).map(|value| value.trim())
    }

    /// Its name, or its manufacturer when the list has no name.
    pub fn name(&self) -> String {
        [self.fact("Description").unwrap_or_default(), &self.vendor]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or("the graphics card")
            .to_string()
    }

    /// Whether it is a dedicated card, when the list says so.
    pub fn dedicated(&self) -> Option<bool> {
        self.fact("Discrete").map(|value| value == "1")
    }

    /// Its place in the order of Windows for high performance, from 0.
    pub fn place(&self) -> Option<u64> {
        self.fact("DxgiHighPerformanceIndex")?.parse().ok()
    }

    /// Its own memory, from a text like "8192 MB".
    pub fn video_memory_mb(&self) -> Option<u64> {
        let number = self.fact("DxgiVideoMemory")?.strip_suffix("MB")?;
        number.trim().parse().ok()
    }
}

/// Picks the card for a model that needs `need_mb` of video memory.
pub fn choose_card(devices: &[ListedDevice], need_mb: u64) -> CardChoice {
    match pick(devices, need_mb) {
        Ok(card) => CardChoice::Card(card),
        Err(why) => CardChoice::None(why),
    }
}

fn pick(devices: &[ListedDevice], need_mb: u64) -> Result<Card, NoCard> {
    let cards: Vec<&ListedDevice> = devices.iter().filter(|d| d.is_card()).collect();
    let first = cards.first().ok_or(NoCard::NoDevice)?;
    let card = cards
        .iter()
        .filter(|d| d.dedicated() == Some(true))
        .min_by_key(|d| d.place().unwrap_or(u64::MAX))
        .ok_or_else(|| NoCard::OnlyIntegrated { name: first.name() })?;
    let name = card.name();
    // Two cards in the first place cannot both be the one the plug-in takes.
    let shared = cards
        .iter()
        .any(|d| d.place() == Some(0) && d.luid() != card.luid());
    if card.place() != Some(0) || shared {
        return Err(NoCard::NotFirstChoice { name });
    }
    let Some(luid) = card.luid() else {
        return Err(NoCard::NoLuid { name });
    };
    let card = Card {
        name,
        luid,
        video_memory_mb: card.video_memory_mb(),
    };
    card.fits(need_mb)?;
    Ok(card)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(provider: &str, vendor: &str, facts: &[(&str, &str)]) -> ListedDevice {
        ListedDevice {
            provider: provider.to_string(),
            is_gpu: true,
            vendor: vendor.to_string(),
            facts: facts
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            library_path: Some("plugin.dll".to_string()),
        }
    }

    /// A card as the plug-in lists it.
    fn card(name: &str, discrete: &str, index: &str, memory: &str, luid: &str) -> ListedDevice {
        device(
            WEBGPU_PROVIDER,
            "vendor",
            &[
                ("Description", name),
                ("Discrete", discrete),
                ("DxgiHighPerformanceIndex", index),
                ("DxgiVideoMemory", memory),
                ("LUID", luid),
            ],
        )
    }

    fn without(mut device: ListedDevice, key: &str) -> ListedDevice {
        assert!(device.facts.remove(key).is_some());
        device
    }

    fn chosen(name: &str, luid: u64, video_memory_mb: Option<u64>) -> CardChoice {
        CardChoice::Card(Card {
            name: name.to_string(),
            luid,
            video_memory_mb,
        })
    }

    /// The device list of a real laptop with two cards, from issue #274. Its
    /// integrated card is there twice, the second time without `Discrete`.
    fn laptop() -> Vec<ListedDevice> {
        vec![
            device(
                WEBGPU_PROVIDER,
                "0x10de",
                &[
                    ("Description", "The dedicated card"),
                    ("Discrete", "1"),
                    ("DxgiAdapterNumber", "1"),
                    ("DxgiHighPerformanceIndex", "0"),
                    ("DxgiVideoMemory", "7956 MB"),
                    ("LUID", "120327"),
                ],
            ),
            device(
                WEBGPU_PROVIDER,
                "0x8086",
                &[
                    ("Description", "The integrated card"),
                    ("Discrete", "0"),
                    ("DxgiAdapterNumber", "0"),
                    ("DxgiHighPerformanceIndex", "1"),
                    ("DxgiVideoMemory", "128 MB"),
                    ("LUID", "114516"),
                ],
            ),
            device(
                WEBGPU_PROVIDER,
                "0x8086",
                &[
                    ("Description", "The integrated card"),
                    ("DxgiAdapterNumber", "2"),
                    ("DxgiHighPerformanceIndex", "3"),
                    ("DxgiVideoMemory", "128 MB"),
                    ("LUID", "252475"),
                ],
            ),
        ]
    }

    #[test]
    fn choose_card_takes_the_dedicated_card_of_a_laptop() {
        let mut devices = laptop();
        let expected = chosen("The dedicated card", 120327, Some(7956));
        assert_eq!(choose_card(&devices, 2048), expected);
        devices.reverse();
        assert_eq!(choose_card(&devices, 2048), expected);
    }

    #[test]
    fn choose_card_never_takes_an_integrated_card() {
        let choice = choose_card(&laptop()[1..], 2048);
        let CardChoice::None(why) = choice else {
            panic!("{choice:?}")
        };
        assert_eq!(
            why,
            NoCard::OnlyIntegrated {
                name: "The integrated card".to_string()
            }
        );
        assert_eq!(why.to_string(), "The integrated card is integrated");
    }

    #[test]
    fn choose_card_takes_the_only_dedicated_card() {
        assert_eq!(
            choose_card(&[card("A", "1", "0", "8192 MB", "7")], 2048),
            chosen("A", 7, Some(8192))
        );
    }

    #[test]
    fn choose_card_takes_the_first_choice_of_two_dedicated_cards() {
        let devices = [
            card("B", "1", "1", "16384 MB", "8"),
            card("A", "1", "0", "8192 MB", "7"),
        ];
        assert_eq!(choose_card(&devices, 2048), chosen("A", 7, Some(8192)));
    }

    #[test]
    fn choose_card_refuses_a_card_the_plugin_would_not_take() {
        let refused = CardChoice::None(NoCard::NotFirstChoice {
            name: "A".to_string(),
        });
        let first = card("A", "1", "1", "8192 MB", "7");
        assert_eq!(choose_card(std::slice::from_ref(&first), 2048), refused);
        // An integrated card in front of it.
        let devices = [card("I", "0", "0", "128 MB", "9"), first];
        assert_eq!(choose_card(&devices, 2048), refused);
        // No place in the order, or one that is no number.
        let device = card("A", "1", "first", "8192 MB", "7");
        assert_eq!(choose_card(std::slice::from_ref(&device), 2048), refused);
        let device = without(device, "DxgiHighPerformanceIndex");
        assert_eq!(choose_card(&[device], 2048), refused);
    }

    #[test]
    fn choose_card_refuses_two_cards_that_both_claim_the_first_place() {
        let a = card("A", "1", "0", "8192 MB", "7");
        let refused = CardChoice::None(NoCard::NotFirstChoice {
            name: "A".to_string(),
        });
        for other in [
            card("B", "1", "0", "8192 MB", "8"),
            card("I", "0", "0", "128 MB", "9"),
        ] {
            assert_eq!(choose_card(&[a.clone(), other], 2048), refused);
        }
        // The same card listed twice is one card.
        assert_eq!(
            choose_card(&[a.clone(), a], 2048),
            chosen("A", 7, Some(8192))
        );
    }

    #[test]
    fn choose_card_counts_a_card_without_the_discrete_key_as_integrated() {
        let device = without(card("A", "1", "0", "8192 MB", "7"), "Discrete");
        assert_eq!(
            choose_card(&[device], 2048),
            CardChoice::None(NoCard::OnlyIntegrated {
                name: "A".to_string()
            })
        );
    }

    #[test]
    fn choose_card_says_when_there_is_no_card() {
        assert_eq!(choose_card(&[], 2048), CardChoice::None(NoCard::NoDevice));
        assert_eq!(NoCard::NoDevice.to_string(), "no graphics card was found");
    }

    #[test]
    fn choose_card_ignores_other_providers_and_processors() {
        let mut cpu = card("CPU", "1", "0", "8192 MB", "7");
        cpu.is_gpu = false;
        let mut other = card("A", "1", "0", "8192 MB", "7");
        other.provider = "CPUExecutionProvider".to_string();
        // The library's own provider with the plug-in's name.
        let mut built_in = card("A", "1", "0", "8192 MB", "7");
        built_in.library_path = None;
        assert_eq!(
            choose_card(&[cpu, other, built_in], 2048),
            CardChoice::None(NoCard::NoDevice)
        );
    }

    #[test]
    fn choose_card_needs_enough_video_memory() {
        let small = [card("A", "1", "0", "1024 MB", "7")];
        let choice = choose_card(&small, 2048);
        assert_eq!(
            choice,
            CardChoice::None(NoCard::TooLittleMemory {
                name: "A".to_string(),
                have_mb: 1024,
                need_mb: 2048
            })
        );
        let CardChoice::None(why) = choice else {
            unreachable!()
        };
        assert_eq!(
            why.to_string(),
            "A has 1024 MB of video memory, 2048 MB are needed"
        );
        assert_eq!(choose_card(&small, 1024), chosen("A", 7, Some(1024)));
    }

    #[test]
    fn choose_card_accepts_a_memory_size_it_cannot_read() {
        for memory in ["a lot", "8 GB", ""] {
            assert_eq!(
                choose_card(&[card("A", "1", "0", memory, "7")], 2048),
                chosen("A", 7, None),
                "{memory:?}"
            );
        }
        let device = without(card("A", "1", "0", "8192 MB", "7"), "DxgiVideoMemory");
        assert_eq!(choose_card(&[device], 2048), chosen("A", 7, None));
    }

    #[test]
    fn choose_card_needs_a_luid() {
        let refused = CardChoice::None(NoCard::NoLuid {
            name: "A".to_string(),
        });
        let device = card("A", "1", "0", "8192 MB", "0x1d607");
        assert_eq!(choose_card(std::slice::from_ref(&device), 2048), refused);
        assert_eq!(choose_card(&[without(device, "LUID")], 2048), refused);
    }

    #[test]
    fn choose_card_names_a_card_without_a_description_by_its_vendor() {
        let device = without(card("A", "1", "0", "8192 MB", "7"), "Description");
        assert_eq!(
            choose_card(&[device], 2048),
            chosen("vendor", 7, Some(8192))
        );
    }

    #[test]
    fn choose_card_has_a_name_for_a_card_that_says_nothing_about_itself() {
        let mut device = card(" ", "0", "0", "128 MB", "7");
        device.vendor = String::new();
        let CardChoice::None(why) = choose_card(&[device], 2048) else {
            panic!("an integrated card was chosen")
        };
        assert_eq!(why.to_string(), "the graphics card is integrated");
    }
}

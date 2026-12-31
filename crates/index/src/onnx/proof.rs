//! Which graphics card ran a model. The plug-in does not say it, so this
//! compares how much video memory this process uses on each card before the
//! model was loaded and after it ran: the weights are hundreds of megabytes,
//! and the card that holds them shows it.
//!
//! Windows counts the use for the whole process. Nothing else in this process
//! uses a graphics card, and other programs are not in the numbers. Whatever
//! still does not fit together is [`Proof::Unknown`], and that means the CPU.

use std::fmt;
use std::time::Duration;

/// How much a card's use must rise to show that it holds the model. The
/// smallest model has about 390 MB of weights.
pub const PROOF_MIN_RISE_MB: u64 = 128;

/// Whether this build can prove a card. Only Windows counts the use of a card
/// for each process, and only the build for x64 has the add-on.
pub const CARD_CAN_BE_PROVEN: bool = cfg!(all(
    windows,
    target_arch = "x86_64",
    feature = "local-embeddings"
));

const MB: u64 = 1024 * 1024;

/// How much memory of one card this process uses now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterUse {
    /// The card's number, as in [`Card::luid`](super::card::Card::luid).
    pub luid: u64,
    pub name: String,
    /// Windows calculates in its place, there is no hardware.
    pub software: bool,
    /// Bytes in the memory that is fast for this card. A dedicated card has
    /// its own.
    pub local: u64,
    /// Bytes in the computer's memory that this card uses. Windows moves
    /// memory here when the other one is short.
    pub non_local: u64,
}

impl AdapterUse {
    /// Both kinds together, so that a move between them changes nothing. Both
    /// belong to this one card.
    fn total(&self) -> u64 {
        self.local.saturating_add(self.non_local)
    }
}

/// How the use of one card changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rise {
    pub luid: u64,
    pub name: String,
    pub software: bool,
    pub local_mb: i64,
    pub non_local_mb: i64,
}

impl fmt::Display for Rise {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let software = if self.software { " (software)" } else { "" };
        let mb = self.local_mb + self.non_local_mb;
        write!(f, "{}{software} {mb:+} MB", self.name)
    }
}

/// What [`prove_card`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    /// The card holds the model, and no other one does.
    Proven,
    /// Another one holds it.
    WrongCard { name: String },
    /// Nobody can tell: why, one line.
    Unknown(String),
}

/// What a load on the card measured, kept for display.
#[derive(Debug, Clone, PartialEq)]
pub struct CardCheck {
    /// What was loaded, for example "embedding model".
    pub what: String,
    /// The name of the card that was asked for.
    pub card: String,
    /// Its number, as in [`Card::luid`](super::card::Card::luid).
    pub luid: u64,
    /// The time for the load and the check.
    pub took: Duration,
    /// The largest difference between a number of the card and the reference.
    pub largest_difference: f32,
    /// How the use of every card changed. It was measured when the first of
    /// the models that are on the card now was loaded, and is empty when
    /// Windows did not say it.
    pub rises: Vec<Rise>,
    /// Whether [`rises`](Self::rises) prove the card. `false` with a model on
    /// the card only when a tester allowed it.
    pub proven: bool,
}

/// How the use of every card in `after` changed. One that was not there
/// before starts at nothing.
pub fn rises(before: &[AdapterUse], after: &[AdapterUse]) -> Vec<Rise> {
    let mb = |now: u64, then: u64| (now as i64).wrapping_sub(then as i64) / MB as i64;
    after
        .iter()
        .map(|now| {
            let then = find(before, now.luid);
            Rise {
                luid: now.luid,
                name: now.name.clone(),
                software: now.software,
                local_mb: mb(now.local, then.map_or(0, |then| then.local)),
                non_local_mb: mb(now.non_local, then.map_or(0, |then| then.non_local)),
            }
        })
        .collect()
}

fn find(list: &[AdapterUse], luid: u64) -> Option<&AdapterUse> {
    list.iter().find(|adapter| adapter.luid == luid)
}

/// Decides whether the card with the number `card_luid` got the model that
/// was loaded between the two readings.
pub fn prove_card(card_luid: u64, before: &[AdapterUse], after: &[AdapterUse]) -> Proof {
    let (Some(_), Some(card)) = (find(before, card_luid), find(after, card_luid)) else {
        return Proof::Unknown("Windows does not list the card".to_string());
    };
    let numbers = || {
        let list = rises(before, after);
        list.iter()
            .map(Rise::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    if before.iter().any(|then| find(after, then.luid).is_none()) {
        return Proof::Unknown(format!(
            "the list of graphics cards changed during the load ({})",
            numbers()
        ));
    }
    let rose = |now: &&AdapterUse| {
        let then = find(before, now.luid).map_or(0, AdapterUse::total);
        now.total().saturating_sub(then) >= PROOF_MIN_RISE_MB * MB
    };
    let others: Vec<&AdapterUse> = after
        .iter()
        .filter(|adapter| adapter.luid != card_luid)
        .filter(rose)
        .collect();
    match (rose(&card), others.first()) {
        (true, None) => Proof::Proven,
        (true, Some(_)) => Proof::Unknown(format!(
            "more than one card took memory during the load ({})",
            numbers()
        )),
        // A remote desktop lists the same card a second time under another
        // number.
        (false, Some(_)) if others.iter().any(|other| other.name == card.name) => {
            Proof::Unknown(format!(
                "Windows lists {} more than once, and another entry took the memory ({})",
                card.name,
                numbers()
            ))
        }
        (false, Some(other)) => Proof::WrongCard {
            name: other.name.clone(),
        },
        (false, None) if after.iter().all(|adapter| adapter.total() == 0) => {
            Proof::Unknown(format!(
                "Windows reports no use of video memory at all, which can happen on a remote \
                 desktop or in a virtual machine ({})",
                numbers()
            ))
        }
        (false, None) => Proof::Unknown(format!(
            "no card took {PROOF_MIN_RISE_MB} MB during the load ({})",
            numbers()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIG: u64 = 7;
    const SMALL: u64 = 8;

    fn adapter(luid: u64, name: &str, local_mb: u64, non_local_mb: u64) -> AdapterUse {
        AdapterUse {
            luid,
            name: name.to_string(),
            software: false,
            local: local_mb * MB,
            non_local: non_local_mb * MB,
        }
    }

    /// The two cards with this use in megabytes, both kinds of each.
    fn cards(big: (u64, u64), small: (u64, u64)) -> Vec<AdapterUse> {
        vec![
            adapter(BIG, "Big Card", big.0, big.1),
            adapter(SMALL, "Small Card", small.0, small.1),
        ]
    }

    fn unknown(before: &[AdapterUse], after: &[AdapterUse]) -> String {
        match prove_card(BIG, before, after) {
            Proof::Unknown(why) => why,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_card_that_alone_took_the_memory_is_proven() {
        let before = cards((50, 10), (5, 0));
        for after in [
            cards((500, 10), (5, 0)),
            cards((178, 10), (5, 0)),
            // A little on the other one, for example for the shaders.
            cards((500, 10), (132, 0)),
        ] {
            assert_eq!(prove_card(BIG, &before, &after), Proof::Proven);
        }
    }

    #[test]
    fn memory_that_windows_moved_still_belongs_to_its_card() {
        // The weights went to the computer's memory.
        let before = cards((50, 0), (0, 0));
        let after = cards((60, 400), (0, 0));
        assert_eq!(prove_card(BIG, &before, &after), Proof::Proven);
        // What was there before only moved.
        let before = cards((400, 0), (0, 0));
        let after = cards((0, 400), (0, 0));
        assert!(matches!(
            prove_card(BIG, &before, &after),
            Proof::Unknown(_)
        ));
    }

    #[test]
    fn another_card_that_took_the_memory_is_the_wrong_one() {
        let before = cards((0, 0), (0, 0));
        let mut after = cards((3, 0), (500, 0));
        let wrong = |name: &str| Proof::WrongCard {
            name: name.to_string(),
        };
        assert_eq!(prove_card(BIG, &before, &after), wrong("Small Card"));
        after[1].name = "Basic Driver".to_string();
        after[1].software = true;
        assert_eq!(prove_card(BIG, &before, &after), wrong("Basic Driver"));
        // One that was not there before.
        let after = [cards((3, 0), (0, 0)), vec![adapter(9, "New Card", 0, 500)]].concat();
        assert_eq!(prove_card(BIG, &before, &after), wrong("New Card"));
    }

    #[test]
    fn a_rise_that_is_too_small_or_on_two_cards_proves_nothing() {
        let before = cards((50, 0), (0, 0));
        assert_eq!(
            unknown(&before, &cards((177, 0), (0, 0))),
            "no card took 128 MB during the load (Big Card +127 MB, Small Card +0 MB)"
        );
        assert_eq!(
            unknown(&before, &cards((20, 0), (1, 1))),
            "no card took 128 MB during the load (Big Card -30 MB, Small Card +2 MB)"
        );
        assert_eq!(
            unknown(&before, &cards((550, 0), (128, 0))),
            "more than one card took memory during the load \
             (Big Card +500 MB, Small Card +128 MB)"
        );
    }

    #[test]
    fn a_driver_that_reports_nothing_proves_nothing() {
        let mut nothing = cards((0, 0), (0, 0));
        nothing[1].software = true;
        assert_eq!(
            unknown(&nothing, &nothing),
            "Windows reports no use of video memory at all, which can happen on a remote \
             desktop or in a virtual machine (Big Card +0 MB, Small Card (software) +0 MB)"
        );
    }

    #[test]
    fn a_list_without_the_card_or_with_a_lost_one_proves_nothing() {
        let before = cards((0, 0), (0, 0));
        let after = cards((500, 0), (0, 0));
        for (before, after) in [
            (&before[1..], &after[..]),
            (&before[..], &after[1..]),
            (&[], &[]),
        ] {
            assert_eq!(unknown(before, after), "Windows does not list the card");
        }
        assert_eq!(
            unknown(&before, &after[..1]),
            "the list of graphics cards changed during the load (Big Card +500 MB)"
        );
    }

    #[test]
    fn a_second_entry_of_the_same_card_is_not_the_wrong_card() {
        let before = [
            adapter(BIG, "Big Card", 0, 0),
            adapter(SMALL, "Big Card", 0, 0),
        ];
        let after = [
            adapter(BIG, "Big Card", 0, 0),
            adapter(SMALL, "Big Card", 500, 0),
        ];
        assert_eq!(
            unknown(&before, &after),
            "Windows lists Big Card more than once, and another entry took the memory \
             (Big Card +0 MB, Big Card +500 MB)"
        );
    }
}

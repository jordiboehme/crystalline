//! How a harness gets the shipped skills: over MCP or as copied files.
//!
//! The decision is pure. It reads the override from config.yaml, the current
//! delivery from the install receipt and a small set of evidence, and returns
//! the delivery with a short reason that doctor and the receipt show to
//! people. It reads no environment variable and does no IO: the caller passes
//! `ANTHROPIC_BASE_URL` in as [`DeliveryEvidence::anthropic_base_url_set`].

use serde::{Deserialize, Serialize};

use crate::time::Stamp;

/// A `skills/list` request counts as fresh evidence for this many days, in
/// both directions.
pub const FRESH_EVIDENCE_DAYS: i64 = 14;

/// Sessions without a fresh `skills/list` before an MCP harness goes back to
/// files. One session after a long break does not count, so a holiday does
/// not move files around.
pub const SESSIONS_BEFORE_WAY_BACK: u32 = 2;

/// A `skills/list` recorded up to this many seconds before a session's start
/// stamp belongs to that session: the harness opens its MCP connection while
/// its session hook runs, so the list can land first. Ten minutes.
pub const LIST_BELONGS_TO_START_SECS: i64 = 10 * 60;

/// The harness asked for the skill list over MCP.
pub const WHY_LISTED: &str = "the harness asked for the skill list over MCP";
/// The override is `on`.
pub const WHY_OVERRIDE_ON: &str = "skills.mcp is set to on for this harness";
/// The override is `off`.
pub const WHY_OVERRIDE_OFF: &str = "skills.mcp is set to off for this harness";
/// A fresh skill list request, but this session reads no MCP skills.
pub const WHY_BASE_URL_KEEPS_FILES: &str =
    "ANTHROPIC_BASE_URL is set, so this session reads no MCP skills";
/// MCP delivery stays while `ANTHROPIC_BASE_URL` is set.
pub const WHY_BASE_URL_KEEPS_MCP: &str = "ANTHROPIC_BASE_URL is set, so the skills stay over MCP";
/// An MCP harness that stopped asking goes back to files.
pub const WHY_NO_LIST_FOR_14_DAYS: &str = "no skill list request for 14 days";
/// No evidence and no earlier choice.
pub const WHY_NO_EVIDENCE: &str = "no skill list request seen yet";
/// Nothing new, so nothing changes.
pub const WHY_UNCHANGED: &str = "no new evidence, so nothing changes";
/// `skills.serve` is off, so the harness keeps its files.
pub const WHY_SERVE_OFF: &str = "skills.serve is off";
/// The harness was installed without the MCP part, so it keeps its files.
pub const WHY_NO_MCP_PART: &str = "no Crystalline MCP server is registered for this harness";

/// The variable that sends a harness's model requests to another endpoint.
/// A session with it set reads no MCP skills.
pub const ANTHROPIC_BASE_URL: &str = "ANTHROPIC_BASE_URL";

/// Whether [`ANTHROPIC_BASE_URL`] counts as set, from the value the caller
/// read from its environment. An empty value counts as not set. The session
/// hook and the MCP bridge both ask this, so they agree on it.
pub fn anthropic_base_url_set(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty())
}

/// What one session start decides for a harness's user-scope row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDecision {
    /// The delivery.
    pub delivery: SkillDelivery,
    /// Why, in the words doctor and the receipt show.
    pub why: &'static str,
    /// A setting decided it (`skills.serve` off, no MCP part, or the
    /// override `on` or `off`), not the evidence.
    pub by_setting: bool,
    /// The evidence with this session counted, when the evidence was read
    /// at all. `None` when `skills.serve` off or a missing MCP part decided
    /// first; the row's counters then stay as they are.
    pub counted: Option<DeliveryEvidence>,
}

/// The decision a session start makes, before anything moves on disk.
/// The session hook carries it out; the MCP bridge reads the same answer to
/// decide what its session lists, so both run exactly this.
///
/// `skills.serve` off and a row without the MCP part decide files before
/// anything else: a recorded `skills/list` (the bridge records it whatever
/// the daemon answers) must never move skills to MCP where they are not
/// served. Otherwise the session is counted ([`session_counted`]) and
/// [`decide`] runs on the counted evidence.
pub fn session_decision(
    serve: crate::config::SkillsServe,
    mcp_part: bool,
    current: Option<SkillDelivery>,
    ovr: SkillDeliveryOverride,
    ev: &DeliveryEvidence,
    now: Stamp,
) -> SessionDecision {
    let guard = if serve == crate::config::SkillsServe::Never {
        Some(WHY_SERVE_OFF)
    } else if !mcp_part {
        Some(WHY_NO_MCP_PART)
    } else {
        None
    };
    if let Some(why) = guard {
        return SessionDecision {
            delivery: SkillDelivery::Files,
            why,
            by_setting: true,
            counted: None,
        };
    }
    let counted = session_counted(ev, now);
    let (delivery, why) = decide(current, ovr, &counted, now);
    SessionDecision {
        delivery,
        why,
        by_setting: ovr != SkillDeliveryOverride::Auto,
        counted: Some(counted),
    }
}

/// How a harness gets its skills.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillDelivery {
    /// Over MCP: the `skills` tool and the `skill://` resources.
    Mcp,
    /// As copied skill files in the harness's skills folder.
    Files,
}

impl SkillDelivery {
    /// The stable spelling, `mcp` or `files`.
    pub fn as_str(self) -> &'static str {
        match self {
            SkillDelivery::Mcp => "mcp",
            SkillDelivery::Files => "files",
        }
    }
}

/// The config.yaml key `skills.mcp.<harness-id>`: `on`, `off` or `auto`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum SkillDeliveryOverride {
    /// Always over MCP.
    On,
    /// Always as files.
    Off,
    /// Decide from evidence.
    #[default]
    Auto,
}

impl SkillDeliveryOverride {
    /// The canonical spelling, `on`, `off` or `auto`.
    pub fn as_str(self) -> &'static str {
        match self {
            SkillDeliveryOverride::On => "on",
            SkillDeliveryOverride::Off => "off",
            SkillDeliveryOverride::Auto => "auto",
        }
    }

    /// Parse `on`, `off`, `auto`, `true` or `false`.
    pub fn parse(value: &str) -> Option<SkillDeliveryOverride> {
        match value {
            "on" | "true" => Some(SkillDeliveryOverride::On),
            "off" | "false" => Some(SkillDeliveryOverride::Off),
            "auto" => Some(SkillDeliveryOverride::Auto),
            _ => None,
        }
    }
}

impl Serialize for SkillDeliveryOverride {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SkillDeliveryOverride {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<SkillDeliveryOverride, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Bool(bool),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Bool(true) => Ok(SkillDeliveryOverride::On),
            Raw::Bool(false) => Ok(SkillDeliveryOverride::Off),
            Raw::Text(text) => SkillDeliveryOverride::parse(text.trim()).ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "skills.mcp.<harness> must be on, off or auto, got '{text}'"
                ))
            }),
        }
    }
}

/// What the decision knows about one harness.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeliveryEvidence {
    /// When the harness's own bridge last answered a `skills/list`.
    pub skills_list_seen_at: Option<Stamp>,
    /// Counted session starts since that list was seen.
    pub sessions_since_seen: u32,
    /// When the last counted session started.
    pub last_session_start: Option<Stamp>,
    /// Whether `ANTHROPIC_BASE_URL` is set in this session.
    pub anthropic_base_url_set: bool,
}

/// Whether `seen` is within [`FRESH_EVIDENCE_DAYS`] of `now`. A stamp in the
/// future counts as fresh: clock skew is small and the bridge wrote it.
fn is_fresh(seen: Option<Stamp>, now: Stamp) -> bool {
    seen.is_some_and(|at| now.since(at).num_days() < FRESH_EVIDENCE_DAYS)
}

/// Decide how skills reach a harness, by precedence:
///
/// 1. override `off` gives files, `on` gives MCP;
/// 2. current MCP with `ANTHROPIC_BASE_URL` set stays MCP;
/// 3. current MCP, no fresh list and at least [`SESSIONS_BEFORE_WAY_BACK`]
///    sessions since the last one, goes back to files;
/// 4. a fresh list with `ANTHROPIC_BASE_URL` set gives files;
/// 5. a fresh list gives MCP;
/// 6. otherwise the current value, files when there is none.
///
/// Fresh evidence counts in both directions, so a harness sent back to files
/// stays there until a new list arrives.
pub fn decide(
    current: Option<SkillDelivery>,
    ovr: SkillDeliveryOverride,
    ev: &DeliveryEvidence,
    now: Stamp,
) -> (SkillDelivery, &'static str) {
    match ovr {
        SkillDeliveryOverride::Off => return (SkillDelivery::Files, WHY_OVERRIDE_OFF),
        SkillDeliveryOverride::On => return (SkillDelivery::Mcp, WHY_OVERRIDE_ON),
        SkillDeliveryOverride::Auto => {}
    }
    let fresh = is_fresh(ev.skills_list_seen_at, now);
    if current == Some(SkillDelivery::Mcp) {
        if ev.anthropic_base_url_set {
            return (SkillDelivery::Mcp, WHY_BASE_URL_KEEPS_MCP);
        }
        if !fresh && ev.sessions_since_seen >= SESSIONS_BEFORE_WAY_BACK {
            return (SkillDelivery::Files, WHY_NO_LIST_FOR_14_DAYS);
        }
    }
    if fresh {
        return if ev.anthropic_base_url_set {
            (SkillDelivery::Files, WHY_BASE_URL_KEEPS_FILES)
        } else {
            (SkillDelivery::Mcp, WHY_LISTED)
        };
    }
    match current {
        Some(kept) => (kept, WHY_UNCHANGED),
        None => (SkillDelivery::Files, WHY_NO_EVIDENCE),
    }
}

/// The evidence after one more counted session start at `now`: when a list
/// was recorded after the last start, or less than
/// [`LIST_BELONGS_TO_START_SECS`] before it (it belongs to that session),
/// the count is 1, else it goes up by one; the last start becomes `now`.
/// The recorder writes only `skills_list_seen_at`.
pub fn session_counted(ev: &DeliveryEvidence, now: Stamp) -> DeliveryEvidence {
    let listed_since_last_start = match (ev.skills_list_seen_at, ev.last_session_start) {
        (Some(seen), Some(start)) => {
            seen > start.saturating_sub(crate::time::saturating_seconds(LIST_BELONGS_TO_START_SECS))
        }
        (Some(_), None) => true,
        (None, _) => false,
    };
    let sessions_since_seen = if listed_since_last_start {
        1
    } else {
        ev.sessions_since_seen.saturating_add(1)
    };
    DeliveryEvidence {
        sessions_since_seen,
        last_session_start: Some(now),
        ..ev.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::saturating_seconds;
    use SkillDelivery::{Files, Mcp};
    use SkillDeliveryOverride::{Auto, Off, On};

    fn now() -> Stamp {
        Stamp::from_ymd_hms(2026, 12, 9, 12, 0, 0).unwrap()
    }

    fn days_ago(n: i64) -> Stamp {
        now().saturating_sub(saturating_seconds(n * 86_400))
    }

    #[test]
    fn decide_follows_the_precedence() {
        let rows = vec![
            (None, Off, Some(1), 1, false, Files, WHY_OVERRIDE_OFF),
            (Some(Mcp), Off, Some(0), 1, true, Files, WHY_OVERRIDE_OFF),
            (None, On, None, 0, true, Mcp, WHY_OVERRIDE_ON),
            (Some(Files), On, Some(40), 9, false, Mcp, WHY_OVERRIDE_ON),
            (None, Auto, None, 0, false, Files, WHY_NO_EVIDENCE),
            (None, Auto, Some(0), 1, false, Mcp, WHY_LISTED),
            (Some(Files), Auto, Some(13), 3, false, Mcp, WHY_LISTED),
            (
                Some(Files),
                Auto,
                Some(0),
                1,
                true,
                Files,
                WHY_BASE_URL_KEEPS_FILES,
            ),
            (
                None,
                Auto,
                Some(0),
                1,
                true,
                Files,
                WHY_BASE_URL_KEEPS_FILES,
            ),
            (
                Some(Mcp),
                Auto,
                Some(30),
                5,
                true,
                Mcp,
                WHY_BASE_URL_KEEPS_MCP,
            ),
            (
                Some(Mcp),
                Auto,
                Some(0),
                1,
                true,
                Mcp,
                WHY_BASE_URL_KEEPS_MCP,
            ),
            (
                Some(Mcp),
                Auto,
                Some(14),
                2,
                false,
                Files,
                WHY_NO_LIST_FOR_14_DAYS,
            ),
            (
                Some(Mcp),
                Auto,
                None,
                2,
                false,
                Files,
                WHY_NO_LIST_FOR_14_DAYS,
            ),
            (Some(Mcp), Auto, Some(30), 1, false, Mcp, WHY_UNCHANGED),
            (Some(Mcp), Auto, Some(13), 9, false, Mcp, WHY_LISTED),
            (Some(Files), Auto, Some(15), 1, false, Files, WHY_UNCHANGED),
            (Some(Files), Auto, Some(15), 9, false, Files, WHY_UNCHANGED),
            (Some(Mcp), On, Some(30), 5, false, Mcp, WHY_OVERRIDE_ON),
            (Some(Files), On, Some(0), 1, true, Mcp, WHY_OVERRIDE_ON),
            (Some(Mcp), Off, Some(30), 5, false, Files, WHY_OVERRIDE_OFF),
            (Some(Files), Off, Some(0), 1, true, Files, WHY_OVERRIDE_OFF),
            (Some(Files), Auto, Some(-1), 1, false, Mcp, WHY_LISTED),
        ];
        for (current, ovr, seen, sessions, base_url, want, why) in rows {
            let ev = DeliveryEvidence {
                skills_list_seen_at: seen.map(days_ago),
                sessions_since_seen: sessions,
                last_session_start: None,
                anthropic_base_url_set: base_url,
            };
            assert_eq!(
                decide(current, ovr, &ev, now()),
                (want, why),
                "current {current:?}, override {ovr:?}, seen {seen:?}, sessions {sessions}, base url {base_url}"
            );
        }
    }

    #[test]
    fn sessions_are_counted_since_the_last_list() {
        let at = now();
        let empty = DeliveryEvidence::default();
        let first = session_counted(&empty, at);
        assert_eq!(first.sessions_since_seen, 1, "no list and no start");
        assert_eq!(first.last_session_start, Some(at));

        let listed = DeliveryEvidence {
            skills_list_seen_at: Some(days_ago(1)),
            sessions_since_seen: 7,
            last_session_start: Some(days_ago(2)),
            ..Default::default()
        };
        assert_eq!(
            session_counted(&listed, at).sessions_since_seen,
            1,
            "a list newer than the last start"
        );

        let no_start = DeliveryEvidence {
            skills_list_seen_at: Some(days_ago(1)),
            sessions_since_seen: 7,
            last_session_start: None,
            ..Default::default()
        };
        assert_eq!(
            session_counted(&no_start, at).sessions_since_seen,
            1,
            "a list and no earlier start"
        );

        let same_instant = DeliveryEvidence {
            skills_list_seen_at: Some(days_ago(2)),
            sessions_since_seen: 3,
            last_session_start: Some(days_ago(2)),
            ..Default::default()
        };
        assert_eq!(
            session_counted(&same_instant, at).sessions_since_seen,
            1,
            "a list at the instant of the last start belongs to that session"
        );

        let old_list = DeliveryEvidence {
            skills_list_seen_at: Some(days_ago(5)),
            sessions_since_seen: 3,
            last_session_start: Some(days_ago(2)),
            ..Default::default()
        };
        let counted = session_counted(&old_list, at);
        assert_eq!(
            counted.sessions_since_seen, 4,
            "a list older than the last start"
        );
        assert_eq!(counted.last_session_start, Some(at));
        assert_eq!(counted.skills_list_seen_at, old_list.skills_list_seen_at);
    }

    /// A harness opens its MCP connection while its session hook runs, so
    /// a list recorded shortly before the last start stamp belongs to that
    /// session.
    #[test]
    fn a_list_just_before_the_last_start_belongs_to_it() {
        let at = now();
        let start = days_ago(1);
        let before = |secs: i64| DeliveryEvidence {
            skills_list_seen_at: Some(start - saturating_seconds(secs)),
            sessions_since_seen: 3,
            last_session_start: Some(start),
            ..Default::default()
        };
        assert_eq!(session_counted(&before(0), at).sessions_since_seen, 1);
        assert_eq!(session_counted(&before(5), at).sessions_since_seen, 1);
        assert_eq!(
            session_counted(&before(LIST_BELONGS_TO_START_SECS - 1), at).sessions_since_seen,
            1
        );
        assert_eq!(
            session_counted(&before(LIST_BELONGS_TO_START_SECS), at).sessions_since_seen,
            4,
            "a list from before that window is older than the last start"
        );
    }

    /// The holiday: the last list before the break came a few seconds
    /// before that session's start stamp. The first session back keeps MCP,
    /// the second goes back to files.
    #[test]
    fn a_holiday_with_the_list_before_the_start_keeps_mcp_once() {
        let last_start = days_ago(20);
        let mut ev = DeliveryEvidence {
            skills_list_seen_at: Some(last_start - saturating_seconds(5)),
            sessions_since_seen: 1,
            last_session_start: Some(last_start),
            ..Default::default()
        };
        let first = now();
        ev = session_counted(&ev, first);
        assert_eq!(ev.sessions_since_seen, 1);
        assert_eq!(
            decide(Some(Mcp), Auto, &ev, first),
            (Mcp, WHY_UNCHANGED),
            "the first session back"
        );
        let second = first + saturating_seconds(3_600);
        ev = session_counted(&ev, second);
        assert_eq!(ev.sessions_since_seen, 2);
        assert_eq!(
            decide(Some(Mcp), Auto, &ev, second),
            (Files, WHY_NO_LIST_FOR_14_DAYS)
        );
    }

    #[test]
    fn the_way_back_then_stays_on_files() {
        let start = now();
        let mut ev = DeliveryEvidence {
            skills_list_seen_at: Some(start),
            ..Default::default()
        };
        let mut current = Some(Mcp);
        let mut switches = Vec::new();
        for day in 1..=20 {
            let at = start.saturating_add(saturating_seconds(day * 86_400));
            ev = session_counted(&ev, at);
            let (next, _) = decide(current, Auto, &ev, at);
            if Some(next) != current {
                switches.push((day, next));
            }
            current = Some(next);
        }
        assert_eq!(switches, vec![(14, Files)], "one switch and no way back");
        assert_eq!(current, Some(Files));
    }

    /// The guards decide before the evidence is read, and the session is
    /// counted only when it is.
    #[test]
    fn the_session_decision_guards_first_and_then_counts() {
        use crate::config::SkillsServe;
        let listed = DeliveryEvidence {
            skills_list_seen_at: Some(days_ago(1)),
            sessions_since_seen: 4,
            last_session_start: Some(days_ago(2)),
            anthropic_base_url_set: false,
        };
        let off = session_decision(SkillsServe::Never, true, Some(Mcp), On, &listed, now());
        assert_eq!(
            off,
            SessionDecision {
                delivery: Files,
                why: WHY_SERVE_OFF,
                by_setting: true,
                counted: None,
            }
        );
        let no_part = session_decision(SkillsServe::Auto, false, None, Auto, &listed, now());
        assert_eq!((no_part.delivery, no_part.why), (Files, WHY_NO_MCP_PART));
        assert!(no_part.by_setting && no_part.counted.is_none());

        let listed_now = session_decision(SkillsServe::Auto, true, None, Auto, &listed, now());
        assert_eq!((listed_now.delivery, listed_now.why), (Mcp, WHY_LISTED));
        assert!(!listed_now.by_setting);
        assert_eq!(
            listed_now.counted,
            Some(session_counted(&listed, now())),
            "the session is counted before the decision"
        );
        let forced = session_decision(SkillsServe::Always, true, None, Off, &listed, now());
        assert_eq!((forced.delivery, forced.why), (Files, WHY_OVERRIDE_OFF));
        assert!(forced.by_setting && forced.counted.is_some());
    }

    #[test]
    fn an_empty_base_url_counts_as_not_set() {
        use std::ffi::OsStr;
        assert!(!anthropic_base_url_set(None));
        assert!(!anthropic_base_url_set(Some(OsStr::new(""))));
        assert!(anthropic_base_url_set(Some(OsStr::new("http://proxy"))));
    }
}

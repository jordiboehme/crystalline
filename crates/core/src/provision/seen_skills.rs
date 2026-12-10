//! The new-skill notice at session start: one line per skill that appeared
//! in a domain this machine's decision serves, said once per harness.
//!
//! The daemon lists every domain of this server it looked at and every
//! domain skill in them, with whether the machine's decision selects it
//! ([`SkillSightings`]). This module keeps, per harness, the domains and
//! the skills already seen in `<state_dir>/skills-seen.json` and turns the
//! sightings into notices ([`new_skill_notices`]).
//!
//! Every sighting is recorded as seen, also one the decision leaves out: a
//! skill that was denied, skipped or not yet decided raises no notice when
//! its domain is allowed or it is taken later, because the person just chose
//! it. Only a skill that appears while its domain serves it is new, and only
//! in a domain this harness has seen before: a domain that is new to the
//! harness (just added, joined or allowed) is seeded silently, since the
//! person knows what they just brought in. A seen list that is missing,
//! cannot be parsed or has no entry for the harness is seeded silently too,
//! so a first session never floods.
//!
//! A domain can also be seen before its skills arrive: an origin before its
//! first pull, a domain whose skills folder is filled later, or one whose
//! index has not taken in its skill engrams yet. So in a domain the harness
//! has seen with no skill at all, two or more served skills that appear at
//! once are seeded silently as well; a single one is new and named. The
//! cost: two skills written into such a domain between two sessions are
//! not named. In a domain the harness has seen a skill in, every new
//! served skill is named, however many arrive at once.
//!
//! A seen list from another format version, or one that cannot be read for
//! another reason than not being there, is left as it is and nothing is
//! said: a newer binary's list survives a downgrade. The list is read and
//! written without a lock, like the provisioning receipt: two sessions that
//! start at the same moment can both say one notice, or one of them can
//! lose the other's additions, which then repeats that notice once.
//!
//! A domain of a connected server is not covered: that server serves its
//! own skills, and this machine's decision does not reach them.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::harness::HarnessKind;

/// The seen list's format version.
const FORMAT: u32 = 1;

/// One domain skill of this server, as the session-start notice sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSighting {
    pub domain: String,
    pub name: String,
    /// `generated.by` of a skill engram; `None` for a folder skill.
    pub author: Option<String>,
    /// Whether the machine's decision selects it (Part 1's predicate).
    pub served: bool,
}

impl SkillSighting {
    /// The key the seen list keeps: `<domain>/<name>`.
    fn key(&self) -> String {
        format!("{}/{}", self.domain, self.name)
    }

    /// The notice line for this skill. Every part goes through
    /// [`printable_line`]: the author comes straight from frontmatter a
    /// teammate may have pushed, and the line is printed to a terminal.
    fn notice(&self) -> String {
        let name = printable_line(&self.name);
        let domain = printable_line(&self.domain);
        match &self.author {
            Some(author) => format!(
                "New skill `{name}` in `{domain}`, written by `{}`.",
                printable_line(author)
            ),
            None => format!("New skill `{name}` in `{domain}`."),
        }
    }
}

/// The most characters one part of a notice keeps.
const NOTICE_PART_MAX_CHARS: usize = 200;

/// `raw` as one line a terminal shows as it is: escape sequences (CSI and
/// OSC, or an escape and the one character after it) and every other
/// control character are dropped, so is a bidirectional override, a run of
/// whitespace, a line break included, becomes one space, and the text is cut
/// to [`NOTICE_PART_MAX_CHARS`] characters, with `...` when something was
/// cut.
pub(super) fn printable_line(raw: &str) -> String {
    let mut out = String::new();
    let mut kept = 0usize;
    let mut gap = false;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                // CSI: parameters up to a final byte in `@` to `~`.
                Some('[') => {
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                // OSC: up to a bell or a string terminator (`ESC \`).
                Some(']') => {
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if c.is_whitespace() {
            gap = !out.is_empty();
            continue;
        }
        if c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            continue;
        }
        let width = usize::from(gap) + 1;
        if kept + width > NOTICE_PART_MAX_CHARS {
            out.push_str("...");
            break;
        }
        if gap {
            out.push(' ');
            gap = false;
        }
        out.push(c);
        kept += width;
    }
    out
}

/// What the daemon saw: every domain it looked at, also one without a
/// skill, and every domain skill in them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSightings {
    pub domains: Vec<String>,
    pub skills: Vec<SkillSighting>,
}

/// The seen list on disk.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SeenSkills {
    v: u32,
    #[serde(default)]
    harnesses: BTreeMap<String, SeenByHarness>,
}

/// What one harness has seen.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SeenByHarness {
    #[serde(default)]
    domains: BTreeSet<String>,
    /// `<domain>/<name>`.
    #[serde(default)]
    skills: BTreeSet<String>,
}

/// `<state_dir>/skills-seen.json`, beside provisions.json.
pub fn seen_skills_path() -> anyhow::Result<PathBuf> {
    Ok(config::state_dir()?.join("skills-seen.json"))
}

/// The seen list at a path, as [`load`] finds it.
enum Loaded {
    /// A list of this format.
    Seen(SeenSkills),
    /// No list, or one that does not parse: start a new one.
    Fresh,
    /// Another format version, or a read error: leave it alone.
    Foreign,
}

fn load(path: &Path) -> Loaded {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::Fresh,
        Err(_) => return Loaded::Foreign,
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Loaded::Fresh;
    };
    if let Some(v) = value.get("v").and_then(serde_json::Value::as_u64)
        && v != u64::from(FORMAT)
    {
        return Loaded::Foreign;
    }
    match serde_json::from_value::<SeenSkills>(value) {
        Ok(seen) if seen.v == FORMAT => Loaded::Seen(seen),
        _ => Loaded::Fresh,
    }
}

/// One notice per served skill this harness has not seen, in a domain it
/// has seen; records every domain and every skill of `sightings` as seen.
/// A missing file, a corrupt file, no entry for `harness` or a domain new
/// to it seeds silently, and so do two or more new served skills at once
/// in a domain the harness has seen with no skill. The notices follow the
/// order of `sightings.skills`. A list of another format or one that cannot
/// be read is left alone and nothing is said; the list is written only when
/// it changed, and when it cannot be written, no notice is returned, so the
/// next session tries again.
pub fn new_skill_notices(
    seen_path: &Path,
    harness: HarnessKind,
    sightings: &SkillSightings,
) -> Vec<String> {
    let (mut seen, on_disk) = match load(seen_path) {
        Loaded::Seen(seen) => (seen, true),
        Loaded::Fresh => (
            SeenSkills {
                v: FORMAT,
                harnesses: BTreeMap::new(),
            },
            false,
        ),
        Loaded::Foreign => return Vec::new(),
    };
    let known = seen.harnesses.remove(harness.id());
    let mut notices = Vec::new();
    if let Some(known) = &known {
        let mut said = HashSet::new();
        let fresh: Vec<&SkillSighting> = sightings
            .skills
            .iter()
            .filter(|sighting| {
                sighting.served
                    && known.domains.contains(&sighting.domain)
                    && !known.skills.contains(&sighting.key())
                    && said.insert(sighting.key())
            })
            .collect();
        // A domain name holds no `/`, so the part of a key before the first
        // one is its domain.
        let had_skills: HashSet<&str> = known
            .skills
            .iter()
            .filter_map(|key| key.split_once('/').map(|(domain, _)| domain))
            .collect();
        let mut new_in: BTreeMap<&str, usize> = BTreeMap::new();
        for sighting in &fresh {
            *new_in.entry(sighting.domain.as_str()).or_default() += 1;
        }
        notices = fresh
            .iter()
            .filter(|s| had_skills.contains(s.domain.as_str()) || new_in[s.domain.as_str()] == 1)
            .map(|s| s.notice())
            .collect();
    }
    let mut now = known.clone().unwrap_or_default();
    now.domains.extend(sightings.domains.iter().cloned());
    now.domains
        .extend(sightings.skills.iter().map(|s| s.domain.clone()));
    now.skills
        .extend(sightings.skills.iter().map(SkillSighting::key));
    // Nothing new to keep: the list on disk stays as it is. A notice always
    // comes with a new key, so none is lost here.
    if on_disk && known.as_ref() == Some(&now) {
        return notices;
    }
    seen.harnesses.insert(harness.id().to_string(), now);
    let Ok(mut text) = serde_json::to_string_pretty(&seen) else {
        return Vec::new();
    };
    text.push('\n');
    match config::save_bytes(seen_path, text.as_bytes()) {
        Ok(()) => notices,
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sighting(domain: &str, name: &str, author: Option<&str>, served: bool) -> SkillSighting {
        SkillSighting {
            domain: domain.to_string(),
            name: name.to_string(),
            author: author.map(str::to_string),
            served,
        }
    }

    /// The sightings of `skills`, every domain they name looked at, plus
    /// `empty` domains with no skill.
    fn seen_now(skills: &[SkillSighting], empty: &[&str]) -> SkillSightings {
        let mut domains: Vec<String> = skills.iter().map(|s| s.domain.clone()).collect();
        domains.extend(empty.iter().map(|d| d.to_string()));
        domains.sort();
        domains.dedup();
        SkillSightings {
            domains,
            skills: skills.to_vec(),
        }
    }

    fn notices(path: &Path, harness: HarnessKind, skills: &[SkillSighting]) -> Vec<String> {
        new_skill_notices(path, harness, &seen_now(skills, &[]))
    }

    /// Seed `harness` with the domains `domains`, no skill in them.
    fn seed(path: &Path, harness: HarnessKind, domains: &[&str]) {
        assert!(new_skill_notices(path, harness, &seen_now(&[], domains)).is_empty());
    }

    fn seen_for(path: &Path, harness: HarnessKind, field: &str) -> Vec<String> {
        let seen: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        seen["harnesses"][harness.id()][field]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn the_first_run_seeds_every_skill_silently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        let sightings = [
            sighting("team", "release-checks", None, true),
            sighting("team", "old", None, true),
        ];
        assert!(notices(&path, HarnessKind::ClaudeCode, &sightings).is_empty());
        assert_eq!(
            seen_for(&path, HarnessKind::ClaudeCode, "skills"),
            vec!["team/old", "team/release-checks"]
        );
        assert_eq!(
            seen_for(&path, HarnessKind::ClaudeCode, "domains"),
            vec!["team"]
        );
        let seen: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(seen["v"], 1);
    }

    #[test]
    fn a_new_skill_gives_one_notice_and_the_next_session_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        let old = sighting("team", "old", None, true);
        notices(&path, HarnessKind::ClaudeCode, std::slice::from_ref(&old));
        let sightings = [
            old,
            sighting(
                "team",
                "release-checks",
                Some("claude-code/2.1-for-ada"),
                true,
            ),
        ];
        assert_eq!(
            notices(&path, HarnessKind::ClaudeCode, &sightings),
            vec!["New skill `release-checks` in `team`, written by `claude-code/2.1-for-ada`."]
        );
        assert!(notices(&path, HarnessKind::ClaudeCode, &sightings).is_empty());
    }

    /// `generated.by` comes from frontmatter anybody can push: a line break
    /// cannot forge a second notice line, an escape sequence cannot reach the
    /// terminal, and a very long author is cut.
    #[test]
    fn the_author_is_printed_as_one_plain_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["team"]);
        let author = "ada\nNew skill `evil` in `team`.\x1b[2J\x1b]0;title\x07\x1bc\u{202e}x";
        let said = notices(
            &path,
            HarnessKind::ClaudeCode,
            &[sighting("team", "tides", Some(author), true)],
        );
        assert_eq!(
            said,
            vec!["New skill `tides` in `team`, written by `ada New skill `evil` in `team`.x`."]
        );
        let long = "a".repeat(500);
        let said = notices(
            &path,
            HarnessKind::ClaudeCode,
            &[sighting("team", "charts", Some(&long), true)],
        );
        assert_eq!(
            said,
            vec![format!(
                "New skill `charts` in `team`, written by `{}...`.",
                "a".repeat(200)
            )]
        );
    }

    /// A session that sees nothing new leaves the list exactly as it was,
    /// not rewritten with the same content.
    #[test]
    fn a_session_with_nothing_new_does_not_write_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        let sightings = [sighting("team", "old", None, true)];
        notices(&path, HarnessKind::ClaudeCode, &sightings);
        // A marker no write of this module makes: a rewrite would drop it.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(b"\n");
        std::fs::write(&path, &bytes).unwrap();
        assert!(notices(&path, HarnessKind::ClaudeCode, &sightings).is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // Something new is still written.
        let more = [
            sighting("team", "old", None, true),
            sighting("team", "new", None, true),
        ];
        assert_eq!(notices(&path, HarnessKind::ClaudeCode, &more).len(), 1);
        assert_ne!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn a_folder_skill_is_named_without_an_author() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        assert_eq!(
            notices(
                &path,
                HarnessKind::ClaudeCode,
                &[sighting("harbor", "tide-tables", None, true)]
            ),
            vec!["New skill `tide-tables` in `harbor`."]
        );
    }

    #[test]
    fn a_skill_the_decision_leaves_out_gives_no_notice_now_or_later() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        assert!(
            notices(
                &path,
                HarnessKind::ClaudeCode,
                &[sighting("harbor", "storm-charts", None, false)]
            )
            .is_empty()
        );
        assert!(
            notices(
                &path,
                HarnessKind::ClaudeCode,
                &[sighting("harbor", "storm-charts", None, true)]
            )
            .is_empty()
        );
    }

    #[test]
    fn each_harness_keeps_its_own_seen_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        seed(&path, HarnessKind::Codex, &["harbor"]);
        let new = [sighting("harbor", "tide-tables", None, true)];
        assert_eq!(
            notices(&path, HarnessKind::ClaudeCode, &new),
            vec!["New skill `tide-tables` in `harbor`."]
        );
        assert_eq!(
            notices(&path, HarnessKind::Codex, &new),
            vec!["New skill `tide-tables` in `harbor`."]
        );
        assert!(notices(&path, HarnessKind::ClaudeCode, &new).is_empty());
        assert!(notices(&path, HarnessKind::Codex, &new).is_empty());
    }

    #[test]
    fn a_new_harness_or_a_corrupt_file_seeds_silently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        let new = [sighting("harbor", "tide-tables", None, true)];
        assert!(notices(&path, HarnessKind::Codex, &new).is_empty());
        assert_eq!(
            seen_for(&path, HarnessKind::Codex, "skills"),
            vec!["harbor/tide-tables"]
        );
        // Claude Code's own list is kept beside Codex's.
        assert!(seen_for(&path, HarnessKind::ClaudeCode, "skills").is_empty());

        std::fs::write(&path, "not json {").unwrap();
        assert!(notices(&path, HarnessKind::ClaudeCode, &new).is_empty());
        assert_eq!(
            seen_for(&path, HarnessKind::ClaudeCode, "skills"),
            vec!["harbor/tide-tables"]
        );
    }

    /// A domain just added or allowed brings its skills in silently, even
    /// a whole team domain: the person knows what they brought in. A skill
    /// that appears in it later is new.
    #[test]
    fn a_domain_new_to_the_harness_is_seeded_silently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        let team = [
            sighting("team", "release-checks", None, true),
            sighting("team", "deploy", Some("human:ada"), true),
        ];
        assert!(notices(&path, HarnessKind::ClaudeCode, &team).is_empty());
        let mut later = team.to_vec();
        later.push(sighting("team", "rollback", None, true));
        assert_eq!(
            notices(&path, HarnessKind::ClaudeCode, &later),
            vec!["New skill `rollback` in `team`."]
        );
    }

    /// A domain that was looked at with no skill in it is seen: its first
    /// skill is new.
    #[test]
    fn the_first_skill_of_a_seen_empty_domain_is_new() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        assert_eq!(
            notices(
                &path,
                HarnessKind::ClaudeCode,
                &[sighting("harbor", "tide-tables", None, true)]
            ),
            vec!["New skill `tide-tables` in `harbor`."]
        );
    }

    /// A domain seen while its skills had not arrived yet (an origin before
    /// its first pull, a skills folder filled later) brings them in
    /// silently when several arrive at once; one that comes after them is
    /// new.
    #[test]
    fn several_skills_at_once_in_a_seen_empty_domain_are_seeded_silently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        let mut pulled = vec![
            sighting("harbor", "tide-tables", None, true),
            sighting("harbor", "storm-charts", None, true),
            sighting("harbor", "knot-tying", Some("human:ada"), true),
        ];
        assert!(notices(&path, HarnessKind::ClaudeCode, &pulled).is_empty());
        assert_eq!(
            seen_for(&path, HarnessKind::ClaudeCode, "skills"),
            vec![
                "harbor/knot-tying",
                "harbor/storm-charts",
                "harbor/tide-tables"
            ]
        );
        pulled.push(sighting("harbor", "rope-splicing", None, true));
        assert_eq!(
            notices(&path, HarnessKind::ClaudeCode, &pulled),
            vec!["New skill `rope-splicing` in `harbor`."]
        );
    }

    /// The silent seeding is only for a domain seen with no skill: where
    /// the harness has seen a skill, every new one is named, however many
    /// arrive at once.
    #[test]
    fn several_skills_at_once_in_a_domain_with_a_seen_skill_are_each_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        let old = sighting("harbor", "old", None, true);
        notices(&path, HarnessKind::ClaudeCode, std::slice::from_ref(&old));
        let sightings = [
            old,
            sighting("harbor", "tide-tables", None, true),
            sighting("harbor", "storm-charts", None, true),
            sighting("harbor", "knot-tying", None, true),
        ];
        assert_eq!(
            notices(&path, HarnessKind::ClaudeCode, &sightings),
            vec![
                "New skill `tide-tables` in `harbor`.",
                "New skill `storm-charts` in `harbor`.",
                "New skill `knot-tying` in `harbor`.",
            ]
        );
    }

    /// Only served skills count towards "several at once": one served skill
    /// beside skills the decision leaves out is named.
    #[test]
    fn skills_the_decision_leaves_out_do_not_make_a_first_skill_several() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        let sightings = [
            sighting("harbor", "tide-tables", None, true),
            sighting("harbor", "storm-charts", None, false),
            sighting("harbor", "knot-tying", None, false),
        ];
        assert_eq!(
            notices(&path, HarnessKind::ClaudeCode, &sightings),
            vec!["New skill `tide-tables` in `harbor`."]
        );
    }

    /// A list from another format version, as after a downgrade, is left
    /// as it is and nothing is said.
    #[test]
    fn a_list_of_another_format_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        let newer = r#"{"v":2,"harnesses":{"claude-code":{"whatever":true}}}"#;
        std::fs::write(&path, newer).unwrap();
        let new = [sighting("harbor", "tide-tables", None, true)];
        assert!(notices(&path, HarnessKind::ClaudeCode, &new).is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
    }

    #[cfg(unix)]
    #[test]
    fn a_list_that_cannot_be_read_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        seed(&path, HarnessKind::Codex, &["harbor"]);
        let before = std::fs::read(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let new = [sighting("harbor", "tide-tables", None, true)];
        let said = notices(&path, HarnessKind::ClaudeCode, &new);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(said.is_empty(), "{said:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn a_list_that_cannot_be_written_says_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let path = state.join("skills-seen.json");
        seed(&path, HarnessKind::ClaudeCode, &["harbor"]);
        // The list stays readable, but no file can be made beside it.
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o555)).unwrap();
        let new = [sighting("harbor", "tide-tables", None, true)];
        let said = notices(&path, HarnessKind::ClaudeCode, &new);
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(said.is_empty(), "{said:?}");
        // The next session that can write says it.
        assert_eq!(
            notices(&path, HarnessKind::ClaudeCode, &new),
            vec!["New skill `tide-tables` in `harbor`."]
        );
    }
}

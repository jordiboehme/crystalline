//! The new-skill notice at session start: one line per skill that appeared
//! in a domain this machine's decision serves, said once per harness.
//!
//! The daemon lists every domain skill of this server with whether the
//! machine's decision selects it ([`SkillSighting`]). This module keeps, per
//! harness, the set of skills already seen in `<state_dir>/skills-seen.json`
//! and turns the sightings into notices ([`new_skill_notices`]).
//!
//! Every sighting is recorded as seen, also one the decision leaves out: a
//! skill that was denied, skipped or not yet decided raises no notice when
//! its domain is allowed or it is taken later, because the person just chose
//! it. Only a skill that appears while its domain serves it is new. A seen
//! list that is missing, cannot be parsed or has no entry for the harness is
//! seeded silently, so a first session never floods.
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

    /// The notice line for this skill.
    fn notice(&self) -> String {
        match &self.author {
            Some(author) => format!(
                "New skill `{}` in `{}`, written by `{author}`.",
                self.name, self.domain
            ),
            None => format!("New skill `{}` in `{}`.", self.name, self.domain),
        }
    }
}

/// The seen list on disk.
#[derive(Debug, Default, Serialize, Deserialize)]
struct SeenSkills {
    v: u32,
    #[serde(default)]
    harnesses: BTreeMap<String, BTreeSet<String>>,
}

/// `<state_dir>/skills-seen.json`, beside provisions.json.
pub fn seen_skills_path() -> anyhow::Result<PathBuf> {
    Ok(config::state_dir()?.join("skills-seen.json"))
}

/// The seen list at `path`, `None` when it is missing, cannot be read or
/// parsed, or carries another format.
fn load(path: &Path) -> Option<SeenSkills> {
    let bytes = std::fs::read(path).ok()?;
    let seen: SeenSkills = serde_json::from_slice(&bytes).ok()?;
    (seen.v == FORMAT).then_some(seen)
}

/// One notice per served sighting this harness has not seen; records every
/// sighting as seen. A missing file, a corrupt file or no entry for
/// `harness` seeds silently and returns nothing. The notices follow the
/// order of `sightings`. When the list cannot be written, no notice is
/// returned, so the next session tries again.
pub fn new_skill_notices(
    seen_path: &Path,
    harness: HarnessKind,
    sightings: &[SkillSighting],
) -> Vec<String> {
    let mut seen = load(seen_path).unwrap_or(SeenSkills {
        v: FORMAT,
        harnesses: BTreeMap::new(),
    });
    let known = seen.harnesses.remove(harness.id());
    let mut notices = Vec::new();
    let mut said = HashSet::new();
    if let Some(known) = &known {
        for sighting in sightings {
            let key = sighting.key();
            if sighting.served && !known.contains(&key) && said.insert(key) {
                notices.push(sighting.notice());
            }
        }
    }
    let mut now = known.unwrap_or_default();
    now.extend(sightings.iter().map(SkillSighting::key));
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

    fn seen_for(path: &Path, harness: HarnessKind) -> Vec<String> {
        let seen: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        seen["harnesses"][harness.id()]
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
        assert!(new_skill_notices(&path, HarnessKind::ClaudeCode, &sightings).is_empty());
        assert_eq!(
            seen_for(&path, HarnessKind::ClaudeCode),
            vec!["team/old", "team/release-checks"]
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
        new_skill_notices(&path, HarnessKind::ClaudeCode, std::slice::from_ref(&old));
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
            new_skill_notices(&path, HarnessKind::ClaudeCode, &sightings),
            vec!["New skill `release-checks` in `team`, written by `claude-code/2.1-for-ada`."]
        );
        assert!(new_skill_notices(&path, HarnessKind::ClaudeCode, &sightings).is_empty());
    }

    #[test]
    fn a_folder_skill_is_named_without_an_author() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        new_skill_notices(&path, HarnessKind::ClaudeCode, &[]);
        assert_eq!(
            new_skill_notices(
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
        new_skill_notices(&path, HarnessKind::ClaudeCode, &[]);
        assert!(
            new_skill_notices(
                &path,
                HarnessKind::ClaudeCode,
                &[sighting("harbor", "storm-charts", None, false)]
            )
            .is_empty()
        );
        assert!(
            new_skill_notices(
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
        new_skill_notices(&path, HarnessKind::ClaudeCode, &[]);
        new_skill_notices(&path, HarnessKind::Codex, &[]);
        let new = [sighting("harbor", "tide-tables", None, true)];
        assert_eq!(
            new_skill_notices(&path, HarnessKind::ClaudeCode, &new),
            vec!["New skill `tide-tables` in `harbor`."]
        );
        assert_eq!(
            new_skill_notices(&path, HarnessKind::Codex, &new),
            vec!["New skill `tide-tables` in `harbor`."]
        );
        assert!(new_skill_notices(&path, HarnessKind::ClaudeCode, &new).is_empty());
        assert!(new_skill_notices(&path, HarnessKind::Codex, &new).is_empty());
    }

    #[test]
    fn a_new_harness_or_a_corrupt_file_seeds_silently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skills-seen.json");
        new_skill_notices(&path, HarnessKind::ClaudeCode, &[]);
        let new = [sighting("harbor", "tide-tables", None, true)];
        assert!(new_skill_notices(&path, HarnessKind::Codex, &new).is_empty());
        assert_eq!(
            seen_for(&path, HarnessKind::Codex),
            vec!["harbor/tide-tables"]
        );
        // Claude Code's own list is kept beside Codex's.
        assert!(seen_for(&path, HarnessKind::ClaudeCode).is_empty());

        std::fs::write(&path, "not json {").unwrap();
        assert!(new_skill_notices(&path, HarnessKind::ClaudeCode, &new).is_empty());
        assert_eq!(
            seen_for(&path, HarnessKind::ClaudeCode),
            vec!["harbor/tide-tables"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_list_that_cannot_be_written_says_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let path = state.join("skills-seen.json");
        new_skill_notices(&path, HarnessKind::ClaudeCode, &[]);
        // The list stays readable, but no file can be made beside it.
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o555)).unwrap();
        let new = [sighting("harbor", "tide-tables", None, true)];
        let notices = new_skill_notices(&path, HarnessKind::ClaudeCode, &new);
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(notices.is_empty(), "{notices:?}");
        // The next session that can write says it.
        assert_eq!(
            new_skill_notices(&path, HarnessKind::ClaudeCode, &new),
            vec!["New skill `tide-tables` in `harbor`."]
        );
    }
}

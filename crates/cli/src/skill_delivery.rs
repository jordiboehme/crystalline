//! The built-in skill files follow a harness's skill delivery.
//!
//! A harness gets the shipped skills either over MCP or as copied files in
//! its skills folder. The session hook decides which (the session half of
//! this module); this half carries the decision out on one user-scope
//! receipt row and on disk. Moving to MCP withdraws the files (an edited one
//! is kept as `SKILL.md.bak`), going back to files writes them again at once,
//! and the rebalance hands Cursor its own copies when the Claude Code folder
//! it reads goes away. Project-scope rows are never touched: a project's
//! skills folder may be committed and shared.

use crystalline_core::{HarnessKind, SkillDelivery};

use crate::install::{self, ReconcileMode};
use crate::receipt::{InstallRecord, Receipt};
use crate::skills_placement::{self, Folders, Placement};

/// Carry out `decided` for `kind`'s user-scope row in `book` and on disk.
///
/// Moving to MCP withdraws the row's skill files from the folder it writes,
/// unless another row still writes that folder (the files stay for it) or
/// `remove_allowed` is false (while `ANTHROPIC_BASE_URL` is set this session
/// reads no MCP skills, so nothing is removed and the row keeps its list).
/// Going back to files after MCP writes the managed set again in install
/// mode, or records the covered marker when another harness's folder covers
/// this one. `Files` without an earlier MCP only records the decision. The
/// rebalance then brings every other row in line.
///
/// Returns the notice lines, without the `[crystalline] ` prefix. A failed
/// withdraw or restore is one notice and leaves the row as it was, so the
/// next session start tries again. A withdraw that fails halfway has
/// already removed the files before the failure; the row stays on files
/// until that retry. A call with nothing to do touches no file and returns
/// no line.
pub(crate) fn apply_delivery(
    book: &mut Receipt,
    kind: HarnessKind,
    decided: SkillDelivery,
    why: &str,
    remove_allowed: bool,
    folders: &Folders<'_>,
) -> Vec<String> {
    let Some(row) = book.find(kind.id(), "user", None).cloned() else {
        return Vec::new();
    };
    match decided {
        SkillDelivery::Mcp => to_mcp(book, kind, row, why, remove_allowed, folders),
        SkillDelivery::Files => to_files(book, kind, row, why, folders),
    }
}

/// Whether a row's list names at least one real skill file.
fn lists_files(row: &InstallRecord) -> bool {
    row.skills
        .iter()
        .any(|s| install::is_plain_skill_name(&s.name))
}

fn to_mcp(
    book: &mut Receipt,
    kind: HarnessKind,
    mut row: InstallRecord,
    why: &str,
    remove_allowed: bool,
    folders: &Folders<'_>,
) -> Vec<String> {
    let name = kind.display_name();
    let was_mcp = row.skills_delivery == Some(SkillDelivery::Mcp);
    let departed = row.clone();
    let dir = skills_placement::write_folder(kind, folders);
    let mut head = (!was_mcp).then(|| format!("{name} gets its skills over MCP now."));
    let mut details = Vec::new();
    if skills_placement::is_covered(&row) {
        // A covered row wrote no files of its own: only its marker goes.
        row.skills.clear();
    } else if row.parts.skills && (!was_mcp || lists_files(&row)) {
        if !remove_allowed {
            if !was_mcp {
                details.push(format!(
                    "The skill files in {} stay while ANTHROPIC_BASE_URL is set.",
                    dir.display()
                ));
            }
        } else {
            let others = skills_placement::other_writers(&dir, book, kind, folders);
            if !others.is_empty() {
                let others: Vec<&str> = others.iter().map(|h| h.display_name()).collect();
                details.push(format!(
                    "The skill files in {} stay for {}.",
                    dir.display(),
                    others.join(" and ")
                ));
            } else {
                match install::withdraw_skills(&dir, &row.skills) {
                    Ok(report) => {
                        if report.statuses().any(|(_, s)| s == "removed-mcp") {
                            details
                                .push(format!("Removed the skill files from {}.", dir.display()));
                        }
                        for skill in report
                            .statuses()
                            .filter(|(_, s)| *s == "kept-bak")
                            .map(|(n, _)| n)
                        {
                            details.push(format!(
                                "Kept your edited {skill} as {}.",
                                dir.join(skill).join("SKILL.md.bak").display()
                            ));
                        }
                    }
                    Err(e) => {
                        return vec![format!(
                            "Could not remove the {name} skill files from {}: {e}",
                            dir.display()
                        )];
                    }
                }
            }
            row.skills.clear();
        }
    }
    row.skills_delivery = Some(SkillDelivery::Mcp);
    row.skills_delivery_why = Some(why.to_string());
    book.upsert(row);
    let mut notices = Vec::new();
    if head.is_some() || !details.is_empty() {
        let mut line = head
            .take()
            .unwrap_or_else(|| format!("{name} gets its skills over MCP."));
        for d in details {
            line.push(' ');
            line.push_str(&d);
        }
        notices.push(line);
    }
    // `departed` seeds a hand-over only on a real move. A row already on
    // MCP has an emptied list, which would hand Cursor nothing and drop the
    // marker and seeds a failed hand-over keeps for its retry.
    let (_, rebalance_notices) =
        skills_placement::rebalance(book, folders, (!was_mcp).then_some(&departed));
    notices.extend(rebalance_notices);
    notices
}

fn to_files(
    book: &mut Receipt,
    kind: HarnessKind,
    mut row: InstallRecord,
    why: &str,
    folders: &Folders<'_>,
) -> Vec<String> {
    let name = kind.display_name();
    let was_mcp = row.skills_delivery == Some(SkillDelivery::Mcp);
    let mut notices = Vec::new();
    if was_mcp {
        let mut line = format!("{name} gets its skills as files again.");
        if row.parts.skills {
            match skills_placement::placement(kind, book, folders) {
                Placement::Covered { folder, by } => {
                    // Files a custom endpoint kept stay listed, so the
                    // rebalance's cover drops the clean ones; otherwise the
                    // marker, which an empty list would lose.
                    if !lists_files(&row) {
                        row.skills = vec![skills_placement::covered_marker(by)];
                    }
                    line.push_str(&format!(
                        " It reads them from {}, which the {} install writes.",
                        folder.display(),
                        by.display_name()
                    ));
                }
                Placement::Write(dir) => {
                    // A folder other rows still write holds their clean
                    // copies: their recorded hashes count as clean too, so
                    // an old copy is updated in place, not kept as an edit.
                    // This row's own hashes come last and win on a clash.
                    let prior: Vec<_> = skills_placement::other_writers(&dir, book, kind, folders)
                        .into_iter()
                        .filter_map(|h| book.find(h.id(), "user", None))
                        .flat_map(|r| r.skills.iter().cloned())
                        .filter(|r| install::is_plain_skill_name(&r.name))
                        .chain(row.skills.iter().cloned())
                        .collect();
                    match install::reconcile_skills(&dir, &prior, ReconcileMode::Install, None) {
                        Ok((_, records)) => row.skills = records,
                        Err(e) => {
                            return vec![format!(
                                "Could not write the {name} skill files to {}: {e}",
                                dir.display()
                            )];
                        }
                    }
                    line.push_str(&format!(" Wrote them to {}.", dir.display()));
                }
            }
        }
        notices.push(line);
    }
    row.skills_delivery = Some(SkillDelivery::Files);
    row.skills_delivery_why = Some(why.to_string());
    book.upsert(row);
    if was_mcp {
        let (_, rebalance_notices) = skills_placement::rebalance(book, folders, None);
        notices.extend(rebalance_notices);
    }
    notices
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::receipt::{Parts, RecordedSkill, sha256_hex};

    const WHY: &str = crystalline_core::harness::skill_delivery::WHY_LISTED;

    struct Home {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        copilot: PathBuf,
    }

    impl Home {
        fn new() -> Home {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let copilot = home.join(".copilot");
            Home {
                _tmp: tmp,
                home,
                copilot,
            }
        }
        fn folders(&self) -> Folders<'_> {
            Folders {
                home: &self.home,
                copilot_home: &self.copilot,
            }
        }
        fn claude(&self) -> PathBuf {
            self.home.join(".claude/skills")
        }
        fn agents(&self) -> PathBuf {
            self.home.join(".agents/skills")
        }
    }

    fn managed() -> Vec<(&'static str, &'static str)> {
        install::managed_skills()
    }

    fn records() -> Vec<RecordedSkill> {
        managed()
            .iter()
            .map(|&(name, body)| RecordedSkill {
                name: name.to_string(),
                sha256: sha256_hex(body.as_bytes()),
            })
            .collect()
    }

    fn seed(dir: &Path) {
        for &(name, body) in managed().iter() {
            write(dir, name, body);
        }
    }

    fn write(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name).join("SKILL.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn skill(dir: &Path, name: &str) -> PathBuf {
        dir.join(name).join("SKILL.md")
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
    }

    fn user_row(harness: &str, skills: Vec<RecordedSkill>) -> InstallRecord {
        InstallRecord {
            harness: harness.to_string(),
            scope: "user".to_string(),
            project_path: None,
            version: env!("CARGO_PKG_VERSION").to_string(),
            parts: Parts {
                mcp: true,
                hooks: true,
                skills: true,
            },
            skills,
            ..Default::default()
        }
    }

    fn marker(by: &str) -> RecordedSkill {
        RecordedSkill {
            name: format!("{}{by}", skills_placement::COVERED_PREFIX),
            sha256: String::new(),
        }
    }

    fn book(rows: Vec<InstallRecord>) -> Receipt {
        let mut b = Receipt::default();
        for r in rows {
            b.upsert(r);
        }
        b
    }

    fn row<'a>(b: &'a Receipt, harness: &str) -> &'a InstallRecord {
        b.find(harness, "user", None).unwrap()
    }

    #[test]
    fn moving_to_mcp_withdraws_in_the_same_call() {
        let h = Home::new();
        seed(&h.claude());
        let mut b = book(vec![user_row("claude-code", records())]);
        let notices = apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        for &(name, _) in managed().iter() {
            assert!(!skill(&h.claude(), name).exists(), "{name}");
        }
        assert_eq!(entries(&h.claude()), 0, "the emptied folders are pruned");
        let r = row(&b, "claude-code");
        assert!(r.skills.is_empty());
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Mcp));
        assert_eq!(r.skills_delivery_why.as_deref(), Some(WHY));
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].contains(&h.claude().display().to_string()),
            "{notices:?}"
        );

        assert!(
            apply_delivery(
                &mut b,
                HarnessKind::ClaudeCode,
                SkillDelivery::Mcp,
                WHY,
                true,
                &h.folders(),
            )
            .is_empty(),
            "a second call has nothing to do and says nothing"
        );
    }

    #[test]
    fn leftover_files_stay_while_a_custom_endpoint_is_set() {
        let h = Home::new();
        seed(&h.claude());
        let mut start = user_row("claude-code", records());
        start.skills_delivery = Some(SkillDelivery::Mcp);
        start.skills_delivery_why = Some(WHY.to_string());
        let mut b = book(vec![start.clone()]);
        let notices = apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            false,
            &h.folders(),
        );
        assert!(notices.is_empty(), "{notices:?}");
        for &(name, body) in managed().iter() {
            assert_eq!(
                std::fs::read_to_string(skill(&h.claude(), name)).unwrap(),
                body
            );
        }
        let r = row(&b, "claude-code");
        assert_eq!(r.skills, start.skills);
        assert_eq!(r.skills_delivery, start.skills_delivery);
        assert_eq!(r.skills_delivery_why, start.skills_delivery_why);

        // Once the endpoint is gone, the leftovers go.
        apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        assert_eq!(entries(&h.claude()), 0);
        assert!(row(&b, "claude-code").skills.is_empty());
    }

    #[test]
    fn an_edited_skill_is_kept_as_bak_and_survives_the_way_back() {
        let h = Home::new();
        seed(&h.claude());
        let edited = managed()[0].0;
        write(&h.claude(), edited, "my own words");
        let mut b = book(vec![user_row("claude-code", records())]);
        let notices = apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        let bak = h.claude().join(edited).join("SKILL.md.bak");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "my own words");
        assert!(!skill(&h.claude(), edited).exists());
        assert!(
            notices
                .iter()
                .any(|n| n.contains(&bak.display().to_string())),
            "{notices:?}"
        );

        let notices = apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Files,
            "back",
            true,
            &h.folders(),
        );
        assert_eq!(notices.len(), 1, "{notices:?}");
        for &(name, body) in managed().iter() {
            assert_eq!(
                std::fs::read_to_string(skill(&h.claude(), name)).unwrap(),
                body,
                "{name}"
            );
        }
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "my own words");
        let r = row(&b, "claude-code");
        assert_eq!(r.skills, records());
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Files));
        assert_eq!(r.skills_delivery_why.as_deref(), Some("back"));
    }

    #[test]
    fn going_back_to_files_restores_at_once_in_install_mode() {
        let h = Home::new();
        let mut start = user_row("claude-code", Vec::new());
        start.skills_delivery = Some(SkillDelivery::Mcp);
        let mut b = book(vec![start]);
        apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Files,
            "back",
            true,
            &h.folders(),
        );
        for &(name, body) in managed().iter() {
            assert_eq!(
                std::fs::read_to_string(skill(&h.claude(), name)).unwrap(),
                body,
                "{name} is written, not read as removed by the person"
            );
        }
        assert_eq!(row(&b, "claude-code").skills, records());
    }

    /// Review Focus 3.
    #[test]
    fn cursor_gets_its_own_copies_when_claude_code_moves_to_mcp() {
        let h = Home::new();
        seed(&h.claude());
        let listed: Vec<RecordedSkill> = records().into_iter().skip(1).collect();
        std::fs::remove_dir_all(h.claude().join(managed()[0].0)).unwrap();
        let mut b = book(vec![
            user_row("claude-code", listed.clone()),
            user_row("cursor", vec![marker("claude-code")]),
        ]);
        apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        assert_eq!(entries(&h.claude()), 0, "~/.claude/skills is empty");
        for &(name, body) in managed().iter() {
            let path = skill(&h.agents(), name);
            if name == managed()[0].0 {
                assert!(!path.exists(), "the skill Claude Code no longer listed");
            } else {
                assert_eq!(std::fs::read_to_string(path).unwrap(), body, "{name}");
            }
        }
        assert_eq!(row(&b, "cursor").skills, listed);

        apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Files,
            "back",
            true,
            &h.folders(),
        );
        assert_eq!(row(&b, "cursor").skills, vec![marker("claude-code")]);
        assert_eq!(entries(&h.agents()), 0, "Cursor's copies left");
        assert!(skill(&h.claude(), managed()[1].0).is_file());
    }

    /// A cover that is on MCP already, with its list emptied, says nothing
    /// about which skills it had: the hand-over writes the full set rather
    /// than none.
    #[test]
    fn a_cover_already_on_mcp_hands_over_the_full_set() {
        let h = Home::new();
        let mut claude = user_row("claude-code", Vec::new());
        claude.skills_delivery = Some(SkillDelivery::Mcp);
        let mut b = book(vec![
            claude,
            user_row("cursor", vec![marker("claude-code")]),
        ]);
        skills_placement::rebalance(&mut b, &h.folders(), None);
        assert_eq!(row(&b, "cursor").skills, records());
        for &(name, _) in managed().iter() {
            assert!(skill(&h.agents(), name).is_file(), "{name}");
        }
    }

    fn seeds(list: &[RecordedSkill]) -> Vec<RecordedSkill> {
        list.iter()
            .map(|r| RecordedSkill {
                name: format!("{}{}", skills_placement::SEED_PREFIX, r.name),
                sha256: r.sha256.clone(),
            })
            .collect()
    }

    /// Review Important 1: a later call on a row already on MCP is no move,
    /// so its emptied list must not seed Cursor's retried hand-over.
    #[test]
    fn a_repeated_move_keeps_cursors_seeded_hand_over() {
        let h = Home::new();
        let listed: Vec<RecordedSkill> = records().into_iter().skip(1).collect();
        let mut claude = user_row("claude-code", Vec::new());
        claude.skills_delivery = Some(SkillDelivery::Mcp);
        let mut cursor_skills = vec![marker("claude-code")];
        cursor_skills.extend(seeds(&listed));
        let cursor = user_row("cursor", cursor_skills.clone());

        // The folder cannot be written: the marker and the seeds stay.
        std::fs::create_dir_all(&h.home).unwrap();
        std::fs::write(h.home.join(".agents"), "a file").unwrap();
        let mut b = book(vec![claude.clone(), cursor.clone()]);
        let notices = apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        assert_eq!(row(&b, "cursor").skills, cursor_skills, "{notices:?}");

        // Once it can, Cursor gets the seeded skills.
        std::fs::remove_file(h.home.join(".agents")).unwrap();
        apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        assert_eq!(row(&b, "cursor").skills, listed);
        assert!(!skill(&h.agents(), managed()[0].0).exists());
        assert!(skill(&h.agents(), managed()[1].0).is_file());
    }

    /// Review Minor 1: a cover on MCP that still lists its files (a custom
    /// endpoint kept them) seeds the hand-over with that list.
    #[test]
    fn a_cover_on_mcp_that_kept_its_list_seeds_the_hand_over() {
        let h = Home::new();
        let listed: Vec<RecordedSkill> = records().into_iter().skip(1).collect();
        let mut claude = user_row("claude-code", listed.clone());
        claude.skills_delivery = Some(SkillDelivery::Mcp);
        let mut b = book(vec![
            claude,
            user_row("cursor", vec![marker("claude-code")]),
        ]);
        skills_placement::rebalance(&mut b, &h.folders(), None);
        assert_eq!(row(&b, "cursor").skills, listed);
        assert!(!skill(&h.agents(), managed()[0].0).exists());
    }

    /// Review Minor 3: going back to files in a folder another row still
    /// writes, a copy matching that row's recorded hash is clean, not an
    /// edit.
    #[test]
    fn a_restore_into_a_shared_folder_reads_the_other_writers_hashes() {
        let h = Home::new();
        seed(&h.agents());
        let old = "an older shipped copy";
        let first = managed()[0].0;
        write(&h.agents(), first, old);
        let mut codex = records();
        codex[0].sha256 = sha256_hex(old.as_bytes());
        let mut gemini = user_row("gemini", Vec::new());
        gemini.skills_delivery = Some(SkillDelivery::Mcp);
        let mut b = book(vec![user_row("codex", codex), gemini]);
        apply_delivery(
            &mut b,
            HarnessKind::Gemini,
            SkillDelivery::Files,
            "back",
            true,
            &h.folders(),
        );
        assert!(
            !h.agents().join(first).join("SKILL.md.bak").exists(),
            "a clean old copy is updated in place"
        );
        assert_eq!(
            std::fs::read_to_string(skill(&h.agents(), first)).unwrap(),
            managed()[0].1
        );
        assert_eq!(row(&b, "gemini").skills, records());
    }

    #[test]
    fn a_first_move_under_a_custom_endpoint_keeps_files_and_list() {
        let h = Home::new();
        seed(&h.claude());
        let mut b = book(vec![user_row("claude-code", records())]);
        let notices = apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            false,
            &h.folders(),
        );
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].contains("stay while ANTHROPIC_BASE_URL is set"),
            "{notices:?}"
        );
        let r = row(&b, "claude-code");
        assert_eq!(r.skills, records());
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Mcp));
        for &(name, _) in managed().iter() {
            assert!(skill(&h.claude(), name).is_file(), "{name}");
        }
    }

    #[test]
    fn a_covered_row_moves_to_mcp_and_back() {
        let h = Home::new();
        seed(&h.claude());
        let mut b = book(vec![
            user_row("claude-code", records()),
            user_row("cursor", vec![marker("claude-code")]),
        ]);
        apply_delivery(
            &mut b,
            HarnessKind::Cursor,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        let r = row(&b, "cursor");
        assert!(r.skills.is_empty());
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Mcp));
        assert_eq!(entries(&h.agents()), 0);
        assert_eq!(entries(&h.claude()), managed().len(), "Claude Code's stay");

        apply_delivery(
            &mut b,
            HarnessKind::Cursor,
            SkillDelivery::Files,
            "back",
            true,
            &h.folders(),
        );
        let r = row(&b, "cursor");
        assert_eq!(r.skills, vec![marker("claude-code")]);
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Files));
        assert_eq!(entries(&h.agents()), 0);
    }

    #[test]
    fn a_failed_withdraw_leaves_the_row_as_it_was() {
        let h = Home::new();
        seed(&h.claude());
        // A folder where the file should be: the read fails.
        let first = managed()[0].0;
        std::fs::remove_file(skill(&h.claude(), first)).unwrap();
        std::fs::create_dir_all(skill(&h.claude(), first)).unwrap();
        let start = user_row("claude-code", records());
        let mut b = book(vec![start.clone()]);
        let notices = apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].starts_with("Could not remove"), "{notices:?}");
        let r = row(&b, "claude-code");
        assert_eq!(r.skills, start.skills);
        assert_eq!(r.skills_delivery, None);
        assert_eq!(r.skills_delivery_why, None);
    }

    /// Review Focus 3.
    #[test]
    fn a_shared_folder_keeps_its_files_for_the_other_writers() {
        let h = Home::new();
        seed(&h.agents());
        let mut b = book(vec![
            user_row("codex", records()),
            user_row("gemini", records()),
        ]);
        let notices = apply_delivery(
            &mut b,
            HarnessKind::Gemini,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        for &(name, body) in managed().iter() {
            assert_eq!(
                std::fs::read_to_string(skill(&h.agents(), name)).unwrap(),
                body
            );
        }
        assert!(row(&b, "gemini").skills.is_empty());
        assert_eq!(row(&b, "codex").skills, records());
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("stay for Codex"), "{notices:?}");
    }

    /// Review Focus 5.
    #[test]
    fn a_project_row_is_never_touched() {
        let h = Home::new();
        let project = h.home.join("work/.claude/skills");
        seed(&project);
        seed(&h.claude());
        let mut proj = user_row("claude-code", records());
        proj.scope = "project".to_string();
        proj.project_path = Some(h.home.join("work").display().to_string());
        let mut b = book(vec![proj.clone(), user_row("claude-code", records())]);
        apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Mcp,
            WHY,
            true,
            &h.folders(),
        );
        assert_eq!(entries(&h.claude()), 0, "the user row moved");
        let p = b
            .find("claude-code", "project", proj.project_path.as_deref())
            .unwrap();
        assert_eq!(p.skills, records());
        assert_eq!(p.skills_delivery, None);
        assert_eq!(p.skills_delivery_why, None);
        for &(name, body) in managed().iter() {
            assert_eq!(
                std::fs::read_to_string(skill(&project, name)).unwrap(),
                body
            );
        }

        let mut only_project = book(vec![proj.clone()]);
        assert!(
            apply_delivery(
                &mut only_project,
                HarnessKind::ClaudeCode,
                SkillDelivery::Mcp,
                WHY,
                true,
                &h.folders(),
            )
            .is_empty()
        );
        let p = only_project
            .find("claude-code", "project", proj.project_path.as_deref())
            .unwrap();
        assert_eq!(p.skills_delivery, None);
    }
}

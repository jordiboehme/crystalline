//! The built-in skill files follow a harness's skill delivery.
//!
//! A harness gets the shipped skills either over MCP or as copied files in its
//! skills folder. The session hook decides which ([`session_start`], the
//! session half of this module); [`apply_delivery`] carries the decision out on
//! one user-scope receipt row and on disk. Moving to MCP withdraws the files
//! (an edited one is kept as `SKILL.md.bak`), going back to files writes them
//! again at once, and the rebalance hands Cursor its own copies when the Claude
//! Code folder it reads goes away. Project-scope rows are never touched: a
//! project's skills folder may be committed and shared.

use crystalline_core::config::GlobalConfig;
use crystalline_core::harness::skill_delivery::{
    ANTHROPIC_BASE_URL, WHY_LISTED, WHY_NO_EVIDENCE, WHY_NO_LIST_FOR_14_DAYS, WHY_UNCHANGED,
    session_decision,
};
use crystalline_core::time::{self, Stamp};
use crystalline_core::{DeliveryEvidence, HarnessKind, SkillDelivery};

use crate::install::{self, ReconcileMode};
use crate::receipt::{self, InstallRecord, Receipt};
use crate::skills_placement::{self, Folders, Placement};

/// The harness whose session start counts and decides its skill delivery,
/// from the hook's `--harness` flag and its payload.
///
/// A run whose stdin is a terminal is a person typing the command, not a hook,
/// and counts nothing. Otherwise only a fresh start counts: the payload's
/// `source` is `startup`, `new` (Copilot) or absent. A `clear`, `compact` or
/// `resume` is the same session going on. A missing or unknown flag names no
/// harness (a hook written before the flag existed decides nothing). A Claude
/// Code hook that runs inside Cursor (its payload has `cursor_version`) is
/// Cursor's session, not a Claude Code one.
pub(crate) fn session_harness(
    stdin_is_terminal: bool,
    flag: Option<&str>,
    source: Option<&str>,
    payload_has_cursor_version: bool,
) -> Option<HarnessKind> {
    if stdin_is_terminal || !matches!(source, None | Some("startup" | "new")) {
        return None;
    }
    let kind = HarnessKind::from_id(flag?)?;
    if kind == HarnessKind::ClaudeCode && payload_has_cursor_version {
        return None;
    }
    Some(kind)
}

/// A `skills/list` recorded less than this many seconds before a session
/// start (or stamped after it) may have landed after that session's MCP
/// bridge read the receipt: the harness opens its MCP connection while its
/// session hook runs. That bridge then hid the skill surface, so a move to
/// MCP that this list decides records MCP but leaves the files for one more
/// start. Two minutes.
pub(crate) const LIST_TOO_RECENT_TO_WITHDRAW_SECS: i64 = 120;

/// Whether a move to MCP may withdraw the skill files in this start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Withdraw {
    /// Remove them now.
    Now,
    /// `ANTHROPIC_BASE_URL` is set: this session reads no MCP skills.
    NotWhileBaseUrlSet,
    /// The list that decided came too late for this session's bridge
    /// ([`LIST_TOO_RECENT_TO_WITHDRAW_SECS`]); the next start removes them.
    NextStart,
}

/// What one counted session start did for a harness.
#[derive(Debug, Default)]
pub(crate) struct SessionStep {
    /// The notice lines. [`decide_and_apply`] gives them without the
    /// `[crystalline] ` prefix, [`session_start`] with it.
    pub(crate) notices: Vec<String>,
    /// The harness reads skills over MCP from now on, but this start held its
    /// files back ([`Withdraw::NextStart`] or
    /// [`Withdraw::NotWhileBaseUrlSet`]): this session reads no MCP skills.
    /// Its provisioned domain skill files and skill engram copies stay for
    /// this start too, so it never ends up with no skills at all. The next
    /// start that may remove files removes them all.
    pub(crate) files_held: bool,
}

/// Whether `ANTHROPIC_BASE_URL` is set for this session. An empty value
/// counts as not set. The MCP bridge reads it the same way.
pub(crate) fn anthropic_base_url_set() -> bool {
    crystalline_core::harness::skill_delivery::anthropic_base_url_set(
        std::env::var_os(ANTHROPIC_BASE_URL).as_deref(),
    )
}

/// Count this session start for `kind`'s user-scope row, decide its skill
/// delivery and carry it out.
///
/// The decision is [`session_decision`], the one the MCP bridge reads too:
/// `skills.serve` off and a row without the MCP part decide files before
/// anything else, so a recorded `skills/list` (the bridge records it
/// whatever the daemon answers) never moves skills to MCP where they are
/// not served, and the override `off` decides files inside `decide`. When
/// `decide` finds nothing new, a recorded reason that names past evidence
/// (a list, no list for 14 days, none yet while no list was ever recorded)
/// stays; one that names a setting or one session's environment is
/// replaced, since it no longer holds. Files are removed only while
/// `ANTHROPIC_BASE_URL` is not set. No user row means nothing to do.
///
/// Returns the notice lines without the `[crystalline] ` prefix (there is a
/// line only when something changed on disk or the delivery moved) and
/// whether this start held the files of a harness on MCP back
/// ([`SessionStep::files_held`]).
pub(crate) fn decide_and_apply(
    book: &mut Receipt,
    kind: HarnessKind,
    global: &GlobalConfig,
    base_url_set: bool,
    now: Stamp,
    folders: &Folders<'_>,
) -> SessionStep {
    let Some(mut row) = book.find(kind.id(), "user", None).cloned() else {
        return SessionStep::default();
    };
    // The same decision the MCP bridge reads for this session's list.
    let decision = session_decision(
        global.skills_serve(),
        row.parts.mcp,
        row.skills_delivery,
        global.skill_delivery_override(kind),
        &DeliveryEvidence {
            skills_list_seen_at: row.skills_list_seen_at,
            sessions_since_seen: row.sessions_since_seen,
            last_session_start: row.last_session_start,
            anthropic_base_url_set: base_url_set,
        },
        now,
    );
    if let Some(counted) = &decision.counted {
        row.sessions_since_seen = counted.sessions_since_seen;
        row.last_session_start = counted.last_session_start;
        // `apply_delivery` reads the row from the book again.
        book.upsert(row.clone());
    }
    let (decided, why) = (decision.delivery, decision.why);
    // "Nothing changes" keeps a reason that names past evidence, so the
    // last real decision stays readable. A reason that names a setting or
    // one session's environment no longer holds once `decide` gets this far
    // with nothing new, so it gives way.
    let kept_why = row.skills_delivery_why.clone().filter(|old| {
        why == WHY_UNCHANGED
            && row.skills_delivery == Some(decided)
            && match old.as_str() {
                WHY_LISTED | WHY_NO_LIST_FOR_14_DAYS => true,
                // "Seen yet" holds only while no list was ever recorded.
                WHY_NO_EVIDENCE => row.skills_list_seen_at.is_none(),
                _ => false,
            }
    });
    let why = kept_why.as_deref().unwrap_or(why);
    // A list this recent may have come after this session's bridge read
    // the receipt and hid the skill surface: keep the files one more start.
    let list_too_recent = row
        .skills_list_seen_at
        .is_some_and(|seen| now.since(seen).num_seconds() < LIST_TOO_RECENT_TO_WITHDRAW_SECS);
    let withdraw = if base_url_set {
        Withdraw::NotWhileBaseUrlSet
    } else if decided == SkillDelivery::Mcp
        && row.skills_delivery != Some(SkillDelivery::Mcp)
        && why == WHY_LISTED
        && list_too_recent
    {
        Withdraw::NextStart
    } else {
        Withdraw::Now
    };
    let was_mcp = row.skills_delivery == Some(SkillDelivery::Mcp);
    let notices = apply_delivery(book, kind, decided, why, withdraw, folders);
    // Held back: a move to MCP in this start, or a row on MCP whose files an
    // earlier start held back and that still lists them. A row on MCP whose
    // files are gone holds nothing, so a session with ANTHROPIC_BASE_URL set
    // brings no file back.
    let files_held = decided == SkillDelivery::Mcp
        && withdraw != Withdraw::Now
        && (!was_mcp || book.find(kind.id(), "user", None).is_some_and(lists_files));
    SessionStep {
        notices,
        files_held,
    }
}

/// The session step of `crystalline prompt system`: [`decide_and_apply`]
/// for `kind` on this user's install receipt, its folders and this
/// session's environment, under the receipt lock.
///
/// Best-effort and quiet, as `install::auto_reconcile` is: no receipt, a busy
/// lock (200 ms), a lock the write fence refuses (inside an app package) and a
/// receipt that is broken or in an unknown format give no line, only a debug
/// log. A failure after the decision ran (the write of the receipt) is one
/// notice line, after the lines about files that moved. The lines carry the
/// `[crystalline] ` prefix and go to stderr. [`SessionStep::files_held`]
/// tells provisioning to leave this harness's files for this start.
pub(crate) fn session_start(kind: HarnessKind, global: &GlobalConfig) -> SessionStep {
    let Ok(path) = receipt::receipt_path() else {
        return SessionStep::default();
    };
    let base_url_set = anthropic_base_url_set();
    let mut step = SessionStep::default();
    let mut ran = false;
    let saved = receipt::update(&path, |book| {
        ran = true;
        let (home, copilot_home) = skills_placement::real_roots();
        let folders = Folders {
            home: &home,
            copilot_home: &copilot_home,
        };
        step = decide_and_apply(book, kind, global, base_url_set, time::now(), &folders);
        book.find(kind.id(), "user", None).is_some()
    });
    let mut lines: Vec<String> = step
        .notices
        .into_iter()
        .map(|n| format!("[crystalline] {n}"))
        .collect();
    match saved {
        Ok(_) => {}
        Err(e) if !ran => tracing::debug!("skill delivery skipped at session start: {e}"),
        // The files may have moved already: their lines stay, the failure
        // follows them, and the next start brings the receipt in line.
        Err(e) => lines.push(format!(
            "[crystalline] Could not record how {} gets its skills: {e}",
            kind.display_name()
        )),
    }
    SessionStep {
        notices: lines,
        files_held: step.files_held,
    }
}

/// Carry out `decided` for `kind`'s user-scope row in `book` and on disk.
///
/// Moving to MCP withdraws the row's skill files from the folder it writes,
/// unless another row still writes that folder (the files stay for it) or
/// `withdraw` holds them back: while `ANTHROPIC_BASE_URL` is set this
/// session reads no MCP skills, and a list that came too late for this
/// session's bridge leaves them for the next start. Then nothing is
/// removed and the row keeps its list, so the next start that may remove
/// them does.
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
    withdraw: Withdraw,
    folders: &Folders<'_>,
) -> Vec<String> {
    let Some(row) = book.find(kind.id(), "user", None).cloned() else {
        return Vec::new();
    };
    match decided {
        SkillDelivery::Mcp => to_mcp(book, kind, row, why, withdraw, folders),
        SkillDelivery::Files => to_files(book, kind, row, why, folders),
    }
}

/// Whether a row's list names at least one real skill file.
fn lists_files(row: &InstallRecord) -> bool {
    row.skills
        .iter()
        .any(|s| install::is_plain_skill_name(&s.name))
}

/// The skill files a row on MCP still has in the folder it writes: every
/// managed skill and every plain name its list records, whose `SKILL.md` is
/// on disk, in the order [`install::withdraw_skills`] visits them. These are
/// what the next session start that may remove files withdraws (a clean
/// copy removed, an edited one kept as `SKILL.md.bak`). Empty for a row not
/// on MCP, without the skills part or covered by another harness, and while
/// another harness on files still writes that folder: the files are its
/// too. Doctor counts the same files.
pub(crate) fn withdrawable_skills(
    kind: HarnessKind,
    row: &InstallRecord,
    book: &Receipt,
    folders: &Folders<'_>,
) -> Vec<String> {
    if row.skills_delivery != Some(SkillDelivery::Mcp)
        || !row.parts.skills
        || skills_placement::is_covered(row)
    {
        return Vec::new();
    }
    let dir = skills_placement::write_folder(kind, folders);
    if skills_placement::folder_written_by_others(&dir, book, kind, folders) {
        return Vec::new();
    }
    let managed = install::managed_skills();
    let mut names: Vec<String> = Vec::new();
    let candidates = managed
        .iter()
        .map(|&(name, _)| name)
        .chain(row.skills.iter().map(|r| r.name.as_str()))
        .filter(|name| install::is_plain_skill_name(name));
    for name in candidates {
        if !names.iter().any(|n| n == name) && dir.join(name).join("SKILL.md").is_file() {
            names.push(name.to_string());
        }
    }
    names
}

fn to_mcp(
    book: &mut Receipt,
    kind: HarnessKind,
    mut row: InstallRecord,
    why: &str,
    withdraw: Withdraw,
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
    } else if row.parts.skills
        && (!was_mcp
            || lists_files(&row)
            || !withdrawable_skills(kind, &row, book, folders).is_empty())
    {
        if withdraw != Withdraw::Now {
            if !was_mcp {
                details.push(match withdraw {
                    Withdraw::NotWhileBaseUrlSet => format!(
                        "The skill files in {} stay while ANTHROPIC_BASE_URL is set.",
                        dir.display()
                    ),
                    _ => format!(
                        "The skill files in {} stay until the next session start.",
                        dir.display()
                    ),
                });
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
                        Ok((report, records)) => {
                            row.skills = records;
                            line.push_str(&format!(" Wrote them to {}.", dir.display()));
                            // An edited copy in the way was moved aside, as
                            // the move to MCP names the ones it keeps.
                            for skill in report
                                .statuses()
                                .filter(|(_, s)| matches!(*s, "updated-backup" | "retired-backup"))
                                .map(|(n, _)| n)
                            {
                                line.push_str(&format!(
                                    " Kept your edited {skill} as {}.",
                                    dir.join(skill).join("SKILL.md.bak").display()
                                ));
                            }
                        }
                        Err(e) => {
                            return vec![format!(
                                "Could not write the {name} skill files to {}: {e}",
                                dir.display()
                            )];
                        }
                    }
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
    use crystalline_core::harness::skill_delivery::{WHY_NO_MCP_PART, WHY_SERVE_OFF};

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
            Withdraw::Now,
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
                Withdraw::Now,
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
            Withdraw::NotWhileBaseUrlSet,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::NotWhileBaseUrlSet,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
            Withdraw::Now,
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
                Withdraw::Now,
                &h.folders(),
            )
            .is_empty()
        );
        let p = only_project
            .find("claude-code", "project", proj.project_path.as_deref())
            .unwrap();
        assert_eq!(p.skills_delivery, None);
    }

    // --- the session half ------------------------------------------------

    use crystalline_core::harness::skill_delivery as why;
    use crystalline_core::time::saturating_seconds;

    fn now() -> Stamp {
        Stamp::from_ymd_hms(2026, 12, 9, 12, 0, 0).unwrap()
    }

    fn days_ago(days: i64) -> Stamp {
        now() - saturating_seconds(days * 86_400)
    }

    fn config(yaml: &str) -> GlobalConfig {
        serde_yaml_ng::from_str(yaml).unwrap()
    }

    #[test]
    fn only_a_startup_counts_and_decides() {
        use HarnessKind::{ClaudeCode, Cursor};
        for source in ["clear", "compact", "resume", ""] {
            assert_eq!(
                session_harness(false, Some("claude-code"), Some(source), false),
                None,
                "{source}"
            );
        }
        for source in [Some("startup"), Some("new"), None] {
            assert_eq!(
                session_harness(false, Some("claude-code"), source, false),
                Some(ClaudeCode),
                "{source:?}"
            );
        }
        assert_eq!(
            session_harness(false, Some("claude-code"), Some("startup"), true),
            None,
            "a Claude Code hook inside Cursor"
        );
        assert_eq!(
            session_harness(false, Some("cursor"), Some("startup"), true),
            Some(Cursor)
        );
        assert_eq!(session_harness(false, None, Some("startup"), false), None);
        assert_eq!(
            session_harness(false, Some("a-future-harness"), Some("startup"), false),
            None
        );
    }

    /// A person typing `prompt system --harness ...` at a terminal is no
    /// session start: there is no hook payload, stdin is the terminal.
    #[test]
    fn a_run_from_a_terminal_counts_nothing() {
        assert_eq!(
            session_harness(true, Some("claude-code"), None, false),
            None
        );
        assert_eq!(
            session_harness(false, Some("claude-code"), None, false),
            Some(HarnessKind::ClaudeCode),
            "piped stdin without a source is a hook"
        );
    }

    /// Interface note 5 and the promise on the bridge's `RelayState`: a
    /// fresh `skills/list` never moves skills to MCP while they are not
    /// served, nor for a harness without the MCP part, nor against `off`.
    #[test]
    fn the_guards_keep_files() {
        let cases = [
            (
                false,
                "skills:\n  mcp:\n    claude-code: on\n",
                WHY_NO_MCP_PART,
            ),
            (true, "skills:\n  serve: false\n", WHY_SERVE_OFF),
            (
                true,
                "skills:\n  serve: false\n  mcp:\n    claude-code: on\n",
                WHY_SERVE_OFF,
            ),
            (
                true,
                "skills:\n  mcp:\n    claude-code: off\n",
                why::WHY_OVERRIDE_OFF,
            ),
        ];
        for (mcp_part, yaml, expected_why) in cases {
            let h = Home::new();
            seed(&h.claude());
            let mut start = user_row("claude-code", records());
            start.parts.mcp = mcp_part;
            start.skills_list_seen_at = Some(now());
            let mut b = book(vec![start]);
            let notices = decide_and_apply(
                &mut b,
                HarnessKind::ClaudeCode,
                &config(yaml),
                false,
                now(),
                &h.folders(),
            )
            .notices;
            assert!(notices.is_empty(), "{yaml}: {notices:?}");
            assert_eq!(entries(&h.claude()), managed().len(), "{yaml}");
            let r = row(&b, "claude-code");
            assert_eq!(r.skills_delivery, Some(SkillDelivery::Files), "{yaml}");
            assert_eq!(r.skills_delivery_why.as_deref(), Some(expected_why));
            assert_eq!(r.skills, records(), "{yaml}");
        }
    }

    /// A harness on MCP gets its files back at once when serving stops.
    #[test]
    fn serving_turned_off_brings_the_files_back() {
        let h = Home::new();
        let mut start = user_row("claude-code", Vec::new());
        start.skills_delivery = Some(SkillDelivery::Mcp);
        start.skills_delivery_why = Some(why::WHY_LISTED.to_string());
        start.skills_list_seen_at = Some(now());
        let mut b = book(vec![start]);
        let notices = decide_and_apply(
            &mut b,
            HarnessKind::ClaudeCode,
            &config("skills:\n  serve: false\n"),
            false,
            now(),
            &h.folders(),
        )
        .notices;
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(entries(&h.claude()), managed().len());
        let r = row(&b, "claude-code");
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Files));
        assert_eq!(r.skills_delivery_why.as_deref(), Some(WHY_SERVE_OFF));
    }

    /// Review Focus 2.
    #[test]
    fn a_harness_whose_org_turns_it_off_gets_its_files_back() {
        let h = Home::new();
        let mut start = user_row("claude-code", Vec::new());
        start.skills_delivery = Some(SkillDelivery::Mcp);
        start.skills_delivery_why = Some(why::WHY_LISTED.to_string());
        // The last list came 15 days ago, a few seconds before that
        // session's start stamp (the MCP connection opens while the hook
        // runs), and then a holiday.
        start.skills_list_seen_at = Some(days_ago(15) - saturating_seconds(5));
        start.last_session_start = Some(days_ago(15));
        let mut b = book(vec![start]);
        let global = GlobalConfig::default();
        let run = |b: &mut Receipt, at: Stamp| {
            decide_and_apply(b, HarnessKind::ClaudeCode, &global, false, at, &h.folders()).notices
        };

        // The first session after it is one session since the list, so
        // nothing changes yet.
        assert!(run(&mut b, now()).is_empty());
        let r = row(&b, "claude-code");
        assert_eq!(r.sessions_since_seen, 1);
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Mcp));
        assert_eq!(
            r.skills_delivery_why.as_deref(),
            Some(why::WHY_LISTED),
            "a real reason is not overwritten by nothing changing"
        );
        assert_eq!(entries(&h.claude()), 0);

        let notices = run(&mut b, now() + saturating_seconds(3_600));
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(
            entries(&h.claude()),
            managed().len(),
            "the six files are back"
        );
        let r = row(&b, "claude-code");
        assert_eq!(r.sessions_since_seen, 2);
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Files));
        assert_eq!(
            r.skills_delivery_why.as_deref(),
            Some(why::WHY_NO_LIST_FOR_14_DAYS)
        );

        assert!(run(&mut b, now() + saturating_seconds(7_200)).is_empty());
        let r = row(&b, "claude-code");
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Files));
        assert_eq!(
            r.skills_delivery_why.as_deref(),
            Some(why::WHY_NO_LIST_FOR_14_DAYS)
        );
        assert_eq!(entries(&h.claude()), managed().len());
    }

    #[test]
    fn a_fresh_list_moves_to_mcp_and_a_custom_endpoint_keeps_the_files() {
        for base_url in [false, true] {
            let h = Home::new();
            seed(&h.claude());
            let mut start = user_row("claude-code", records());
            // Well before this start: the bridge of this session read it.
            start.skills_list_seen_at = Some(now() - saturating_seconds(300));
            start.last_session_start = Some(now() - saturating_seconds(600));
            start.sessions_since_seen = 1;
            let mut b = book(vec![start]);
            let notices = decide_and_apply(
                &mut b,
                HarnessKind::ClaudeCode,
                &GlobalConfig::default(),
                base_url,
                now(),
                &h.folders(),
            )
            .notices;
            let r = row(&b, "claude-code");
            assert_eq!(r.last_session_start, Some(now()));
            assert_eq!(r.sessions_since_seen, 1);
            if base_url {
                assert!(notices.is_empty(), "{notices:?}");
                assert_eq!(r.skills_delivery, Some(SkillDelivery::Files));
                assert_eq!(
                    r.skills_delivery_why.as_deref(),
                    Some(why::WHY_BASE_URL_KEEPS_FILES)
                );
                assert_eq!(entries(&h.claude()), managed().len());
            } else {
                assert_eq!(notices.len(), 1, "{notices:?}");
                assert_eq!(r.skills_delivery, Some(SkillDelivery::Mcp));
                assert_eq!(r.skills_delivery_why.as_deref(), Some(why::WHY_LISTED));
                assert_eq!(entries(&h.claude()), 0);
            }
        }
    }

    /// Review Important 1: session 1's own bridge read the row on files,
    /// then its `skills/list` was recorded, then its hook decides MCP. The
    /// bridge hid the surface, so the files stay for this session and the
    /// row says MCP. The next start withdraws them and Cursor gets its own
    /// copies.
    #[test]
    fn a_list_recorded_just_before_the_hook_moves_the_files_one_start_later() {
        let h = Home::new();
        seed(&h.claude());
        let mut start = user_row("claude-code", records());
        start.last_session_start = Some(days_ago(1));
        start.sessions_since_seen = 3;
        // The list this session's own bridge recorded, seconds ago.
        start.skills_list_seen_at = Some(now() - saturating_seconds(5));
        let mut b = book(vec![start, user_row("cursor", vec![marker("claude-code")])]);
        let step = decide_and_apply(
            &mut b,
            HarnessKind::ClaudeCode,
            &GlobalConfig::default(),
            false,
            now(),
            &h.folders(),
        );
        assert!(step.files_held, "provisioning leaves the files too");
        let notices = step.notices;
        let r = row(&b, "claude-code");
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Mcp));
        assert_eq!(r.skills_delivery_why.as_deref(), Some(why::WHY_LISTED));
        assert_eq!(r.skills, records(), "the row keeps its list");
        assert_eq!(entries(&h.claude()), managed().len(), "{notices:?}");
        assert!(
            notices
                .iter()
                .any(|n| n.contains("stay until the next session start")),
            "{notices:?}"
        );

        let next = now() + saturating_seconds(3_600);
        let step = decide_and_apply(
            &mut b,
            HarnessKind::ClaudeCode,
            &GlobalConfig::default(),
            false,
            next,
            &h.folders(),
        );
        assert!(!step.files_held, "the next start removes them all");
        let notices = step.notices;
        let r = row(&b, "claude-code");
        assert_eq!(r.skills_delivery, Some(SkillDelivery::Mcp));
        assert!(r.skills.is_empty(), "{notices:?}");
        assert_eq!(entries(&h.claude()), 0, "{notices:?}");
        assert_eq!(row(&b, "cursor").skills, records());
        for &(name, _) in managed().iter() {
            assert!(skill(&h.agents(), name).is_file(), "{name}");
        }
    }

    /// A built-in skill file found in the folder of a row already on MCP
    /// whose list is empty (a hand copy, a restored backup) goes at the next
    /// counted start, under the withdraw rules: a clean copy is removed and
    /// an edited one is kept as `SKILL.md.bak`. Doctor counts the same files.
    #[test]
    fn a_stray_built_in_file_of_an_mcp_row_goes_at_the_next_start() {
        let h = Home::new();
        let (clean, edited) = (managed()[0], managed()[1]);
        write(&h.claude(), clean.0, clean.1);
        write(&h.claude(), edited.0, "my own words");
        let mut start = user_row("claude-code", Vec::new());
        start.skills_delivery = Some(SkillDelivery::Mcp);
        start.skills_delivery_why = Some(why::WHY_LISTED.to_string());
        start.skills_list_seen_at = Some(days_ago(1));
        start.last_session_start = Some(days_ago(1));
        let mut b = book(vec![start]);
        assert_eq!(
            withdrawable_skills(
                HarnessKind::ClaudeCode,
                row(&b, "claude-code"),
                &b,
                &h.folders()
            ),
            vec![clean.0.to_string(), edited.0.to_string()]
        );

        let notices = decide_and_apply(
            &mut b,
            HarnessKind::ClaudeCode,
            &GlobalConfig::default(),
            false,
            now(),
            &h.folders(),
        )
        .notices;
        assert!(!skill(&h.claude(), clean.0).exists(), "{notices:?}");
        assert!(!skill(&h.claude(), edited.0).exists(), "{notices:?}");
        assert!(
            h.claude().join(edited.0).join("SKILL.md.bak").is_file(),
            "{notices:?}"
        );
        assert!(row(&b, "claude-code").skills.is_empty());
        assert!(
            withdrawable_skills(
                HarnessKind::ClaudeCode,
                row(&b, "claude-code"),
                &b,
                &h.folders()
            )
            .is_empty()
        );
    }

    /// The same file stays while another harness on files writes the folder,
    /// and while `ANTHROPIC_BASE_URL` is set.
    #[test]
    fn a_stray_built_in_file_stays_for_another_writer_and_the_endpoint() {
        let h = Home::new();
        let clean = managed()[0];
        write(&h.agents(), clean.0, clean.1);
        let mut codex = user_row("codex", Vec::new());
        codex.skills_delivery = Some(SkillDelivery::Mcp);
        codex.skills_delivery_why = Some(why::WHY_LISTED.to_string());
        codex.skills_list_seen_at = Some(days_ago(1));
        codex.last_session_start = Some(days_ago(1));
        let mut b = book(vec![codex.clone(), user_row("gemini", records())]);
        assert!(
            withdrawable_skills(HarnessKind::Codex, row(&b, "codex"), &b, &h.folders()).is_empty()
        );
        let notices = decide_and_apply(
            &mut b,
            HarnessKind::Codex,
            &GlobalConfig::default(),
            false,
            now(),
            &h.folders(),
        )
        .notices;
        assert!(skill(&h.agents(), clean.0).is_file(), "{notices:?}");
        assert!(notices.is_empty(), "{notices:?}");

        let mut b = book(vec![codex]);
        decide_and_apply(
            &mut b,
            HarnessKind::Codex,
            &GlobalConfig::default(),
            true,
            now(),
            &h.folders(),
        );
        assert!(skill(&h.agents(), clean.0).is_file());
    }

    /// A list stamped a little in the future (clock skew) is as recent as
    /// one seconds old; one older than the window moves at once.
    #[test]
    fn only_a_list_inside_the_window_holds_the_files_back() {
        for (seen_secs_ago, files_stay) in [
            (-5, true),
            (0, true),
            (LIST_TOO_RECENT_TO_WITHDRAW_SECS - 1, true),
            (LIST_TOO_RECENT_TO_WITHDRAW_SECS, false),
            (600, false),
        ] {
            let h = Home::new();
            seed(&h.claude());
            let mut start = user_row("claude-code", records());
            start.last_session_start = Some(days_ago(1));
            start.skills_list_seen_at = Some(now() - saturating_seconds(seen_secs_ago));
            let mut b = book(vec![start]);
            let step = decide_and_apply(
                &mut b,
                HarnessKind::ClaudeCode,
                &GlobalConfig::default(),
                false,
                now(),
                &h.folders(),
            );
            assert_eq!(step.files_held, files_stay, "{seen_secs_ago}");
            assert_eq!(
                row(&b, "claude-code").skills_delivery,
                Some(SkillDelivery::Mcp),
                "{seen_secs_ago}"
            );
            let expected = if files_stay { managed().len() } else { 0 };
            assert_eq!(entries(&h.claude()), expected, "{seen_secs_ago}");
        }
    }

    /// The override `on` moves at once whatever the list's age: the bridge
    /// read MCP from the same setting.
    #[test]
    fn the_override_on_withdraws_at_once() {
        let h = Home::new();
        seed(&h.claude());
        let mut start = user_row("claude-code", records());
        start.skills_list_seen_at = Some(now() - saturating_seconds(5));
        let mut b = book(vec![start]);
        decide_and_apply(
            &mut b,
            HarnessKind::ClaudeCode,
            &config("skills:\n  mcp:\n    claude-code: on\n"),
            false,
            now(),
            &h.folders(),
        );
        assert_eq!(entries(&h.claude()), 0);
    }

    #[test]
    fn no_user_row_decides_nothing() {
        let h = Home::new();
        let mut b = book(vec![user_row("codex", Vec::new())]);
        assert!(
            decide_and_apply(
                &mut b,
                HarnessKind::ClaudeCode,
                &GlobalConfig::default(),
                false,
                now(),
                &h.folders(),
            )
            .notices
            .is_empty()
        );
        let r = row(&b, "codex");
        assert_eq!(r.skills_delivery, None);
        assert_eq!(r.last_session_start, None);
    }

    /// A reason that names a setting or one session's environment goes once
    /// that no longer holds; a reason that names evidence stays while
    /// nothing changes.
    #[test]
    fn a_reason_about_a_setting_goes_when_the_setting_does() {
        let cases = [
            (
                SkillDelivery::Files,
                why::WHY_OVERRIDE_OFF,
                why::WHY_UNCHANGED,
            ),
            (SkillDelivery::Files, WHY_SERVE_OFF, why::WHY_UNCHANGED),
            (SkillDelivery::Files, WHY_NO_MCP_PART, why::WHY_UNCHANGED),
            (
                SkillDelivery::Files,
                why::WHY_BASE_URL_KEEPS_FILES,
                why::WHY_UNCHANGED,
            ),
            (SkillDelivery::Mcp, why::WHY_OVERRIDE_ON, why::WHY_UNCHANGED),
            (
                SkillDelivery::Mcp,
                why::WHY_BASE_URL_KEEPS_MCP,
                why::WHY_UNCHANGED,
            ),
            (
                SkillDelivery::Files,
                why::WHY_NO_EVIDENCE,
                why::WHY_NO_EVIDENCE,
            ),
            (
                SkillDelivery::Files,
                why::WHY_NO_LIST_FOR_14_DAYS,
                why::WHY_NO_LIST_FOR_14_DAYS,
            ),
            (SkillDelivery::Mcp, why::WHY_LISTED, why::WHY_LISTED),
        ];
        for (delivery, old, expected) in cases {
            let h = Home::new();
            let mut start = user_row("claude-code", Vec::new());
            start.parts.skills = false;
            start.skills_delivery = Some(delivery);
            start.skills_delivery_why = Some(old.to_string());
            start.last_session_start = Some(days_ago(1));
            let mut b = book(vec![start]);
            decide_and_apply(
                &mut b,
                HarnessKind::ClaudeCode,
                &GlobalConfig::default(),
                false,
                now(),
                &h.folders(),
            );
            let r = row(&b, "claude-code");
            assert_eq!(r.skills_delivery, Some(delivery), "{old}");
            assert_eq!(r.skills_delivery_why.as_deref(), Some(expected), "{old}");
        }
    }

    /// "No skill list request yet" goes once a list was recorded, even
    /// one that is stale by now.
    #[test]
    fn no_evidence_stays_only_while_no_list_was_recorded() {
        let h = Home::new();
        let mut start = user_row("claude-code", Vec::new());
        start.parts.skills = false;
        start.skills_delivery = Some(SkillDelivery::Files);
        start.skills_delivery_why = Some(why::WHY_NO_EVIDENCE.to_string());
        start.skills_list_seen_at = Some(days_ago(20));
        start.last_session_start = Some(days_ago(1));
        let mut b = book(vec![start]);
        decide_and_apply(
            &mut b,
            HarnessKind::ClaudeCode,
            &GlobalConfig::default(),
            false,
            now(),
            &h.folders(),
        );
        assert_eq!(
            row(&b, "claude-code").skills_delivery_why.as_deref(),
            Some(why::WHY_UNCHANGED)
        );
    }

    /// The Task 4 review: the way back names an edited copy it moved aside.
    #[test]
    fn the_way_back_names_an_edited_copy_it_kept() {
        let h = Home::new();
        let edited = managed()[0].0;
        write(&h.claude(), edited, "my own words");
        let mut start = user_row("claude-code", Vec::new());
        start.skills_delivery = Some(SkillDelivery::Mcp);
        let mut b = book(vec![start]);
        let notices = apply_delivery(
            &mut b,
            HarnessKind::ClaudeCode,
            SkillDelivery::Files,
            "back",
            Withdraw::Now,
            &h.folders(),
        );
        let bak = h.claude().join(edited).join("SKILL.md.bak");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "my own words");
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].contains(&format!("Kept your edited {edited} as {}.", bak.display())),
            "{notices:?}"
        );
    }
}

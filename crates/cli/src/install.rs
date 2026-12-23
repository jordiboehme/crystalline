//! `crystalline install` / `crystalline uninstall`: one idempotent step that
//! wires a coding harness up to Crystalline, and its exact reverse.
//!
//! A full setup is three parts: register the MCP server, install the
//! `SessionStart` routing hook, the `Stop` capture-nudge hook and the
//! `UserPromptSubmit` recall hook, and copy the six topical skills into the
//! harness's skill folder. `install` does all three (each skippable with
//! `--skip-mcp`/`--skip-hooks`/`--skip-skills`);
//! `uninstall` takes them back out. Both are static: no database, service or
//! daemon connection, and no Tokio runtime, exactly like `verify`, `prompt`
//! and `hook`.
//!
//! The one hard rule everything here bends to is that foreign data is sacred.
//! A harness settings file is the user's, shared with every other tool that
//! writes hooks into it. Any hook entry, key or structure that is not exactly
//! Crystalline's own must survive both install and uninstall unchanged in
//! meaning. So the JSON edit parses the whole file to a value, merges or
//! removes only the managed entries, and writes back only when something
//! actually changed: a second install re-runs to a byte-identical no-op, and
//! a file this process cannot parse is a hard error naming the path, never an
//! overwrite. When a write is genuinely needed the output is pretty-printed
//! with a trailing newline, so foreign keys are preserved semantically even
//! though their original byte formatting is not.
//!
//! Every install run records what it did in the install receipt
//! (`receipt.rs`, `<state_dir>/installs.json`): binary version, chosen
//! parts and each skill's content hash as written. The receipt is what a
//! later binary reconciles against - updating old untouched skills in
//! place, preserving edited ones as `SKILL.md.bak` and retiring skills the
//! newer version no longer ships - and what the session-start auto-update
//! in `prompt system` replays install options from.
//!
//! Presence is decided by command string, ignoring the hook group's matcher,
//! so the hand-written `startup` recipe from docs/learning-loop.md counts as already installed
//! (no duplicate is added) and is removed on uninstall like any managed
//! entry. That test is on the command's leading words, not the whole string,
//! because a managed command now carries `--harness <id>` and an install
//! written by an older release does not: an entry whose leading words are
//! ours is ours whatever trails it. Rewriting one is a separate and much
//! narrower question - only a spelling this project itself has ever written
//! is rewritten in place to the current one, so an install heals its hook
//! commands on the first run of a new version while a command somebody typed
//! by hand keeps every flag they gave it. The command string is all that
//! heals: an existing group's matcher and timeout are left exactly as they
//! were found, so a group an older release wrote with a narrower matcher
//! keeps it. The MCP registration shells out to the
//! harness's own CLI (`claude`,
//! `codex` or `copilot`); a missing or failing CLI is never fatal - it prints
//! the command to run by hand and the rest of the install still proceeds.
//!
//! Hooks come in two styles. Claude Code and Codex share a settings file
//! with other tools, so their hooks are merged into it under the
//! foreign-data rule above. The GitHub Copilot CLI instead reads every
//! `*.json` under its hooks folder, so Crystalline writes a dedicated
//! `crystalline.json` there: entirely its own by name, created on install
//! and deleted on uninstall (unless a person added their own entries into
//! it, which survive like any foreign data).
//!
//! `crystalline install claude-desktop` does not come through here. Claude
//! Desktop is not a harness: it gets an extension built on this machine
//! instead of an MCP entry, hooks and skill copies, and keeps its own record
//! instead of a receipt row. That flow lives in `install_desktop.rs`.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value, json};

use crystalline_core::time::{self, Stamp};
use crystalline_core::{HarnessKind, HarnessPaths, SessionFormat, config, harness_paths};
use crystalline_service::{CliCapture, CliRun, run_harness_cli, run_harness_cli_capture};

use crate::install_profile;
use crate::receipt;
use crate::skills_placement;
use crate::update;

/// The command the `SessionStart` hook runs: re-inject the knowledge routing
/// prompt at session start.
pub(crate) const SESSION_START_COMMAND: &str = "crystalline prompt system";

/// The command the `Stop` hook runs: the once-per-session capture nudge
/// decided by [`crate::hook`].
pub(crate) const STOP_COMMAND: &str = "crystalline hook stop";

/// The command the `UserPromptSubmit` hook runs: the per-prompt recall
/// decided by [`crate::recall`].
pub(crate) const PROMPT_COMMAND: &str = "crystalline hook prompt";

/// The `SessionStart` command for the GitHub Copilot CLI, which parses a
/// hook's stdout as one JSON document and drops plain text: the copilot
/// format wraps the routing prompt in an `additionalContext` envelope and
/// suppresses itself on a resumed session, standing in for the matcher the
/// other harnesses get.
pub(crate) const SESSION_START_COMMAND_COPILOT: &str = "crystalline prompt system --format copilot";

/// The session-start command for Cursor, which reads an `additional_context`
/// JSON reply.
const SESSION_START_COMMAND_CURSOR: &str = "crystalline prompt system --format cursor";

/// The session-start command for Gemini CLI and Qwen Code, which read the
/// `hookSpecificOutput` envelope.
const SESSION_START_COMMAND_HOOK_SPECIFIC: &str =
    "crystalline prompt system --format hook-specific";

/// The `SessionStart` command a harness's managed hook runs, without the
/// harness flag: the base spelling every presence test asks for, so both an
/// install written before `--harness` existed and one written after it read
/// as present. `doctor` calls this for exactly that reason.
///
/// The profile harnesses take the format from their profile row.
pub(crate) fn session_start_command(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::ClaudeCode | HarnessKind::Codex => SESSION_START_COMMAND,
        HarnessKind::Copilot => SESSION_START_COMMAND_COPILOT,
        HarnessKind::Cursor
        | HarnessKind::Kiro
        | HarnessKind::Gemini
        | HarnessKind::Qwen
        | HarnessKind::OpenCode => match harness.profile().session_format {
            SessionFormat::Text => SESSION_START_COMMAND,
            SessionFormat::Copilot => SESSION_START_COMMAND_COPILOT,
            SessionFormat::Cursor => SESSION_START_COMMAND_CURSOR,
            SessionFormat::HookSpecific => SESSION_START_COMMAND_HOOK_SPECIFIC,
        },
    }
}

/// The two commands a harness's managed hooks run, in `[SessionStart, Stop]`
/// order: that harness's base spelling plus `--harness <id>`, so a hook knows
/// at run time which harness it is answering and can reply in the shape that
/// harness honours. Install, the session-start reconcile and every rewrite go
/// through this, so no call site builds the string itself.
///
/// `--format copilot` deliberately stays a flag of its own on the routing
/// command rather than being folded into `--harness`. It selects an output
/// shape, and the two coincide today only because Copilot is the single
/// harness that needs an envelope; the day a second one does, or Copilot
/// wants a different shape, the flags would have to come apart again. They
/// can merge later if that day never arrives.
pub(crate) fn managed_hook_commands(harness: HarnessKind) -> [String; 2] {
    let id = harness.id();
    [
        format!("{} --harness {id}", session_start_command(harness)),
        format!("{STOP_COMMAND} --harness {id}"),
    ]
}

/// The `UserPromptSubmit` command a harness's managed hook runs: the base
/// spelling plus `--harness <id>`, exactly as [`managed_hook_commands`]
/// builds the other two, so the hook knows at run time which harness's
/// payload shape it is reading.
///
/// Written for every harness, Copilot included, as forward compatibility
/// (ruled 2026-09-21): a config-file `UserPromptSubmit` hook's output is
/// dropped by Copilot today, so its copy of this hook runs and produces
/// nothing a person ever sees - `crystalline doctor` is what reports that
/// fact rather than this function refusing to write the entry. The `Option`
/// return stays for the day a harness that cannot run this hook at all (no
/// `UserPromptSubmit`-shaped event, rather than merely a dropped-output one)
/// needs `None`.
pub(crate) fn prompt_hook_command(harness: HarnessKind) -> Option<String> {
    Some(format!("{PROMPT_COMMAND} --harness {}", harness.id()))
}

/// Whether a harness actually surfaces the `UserPromptSubmit` hook's stdout
/// to the person it runs for - the one fact `crystalline doctor` needs to
/// decide whether to add the "inert" note beside a present prompt hook and
/// whether that hook counts toward its "partial setup" hint. `false` only
/// for Copilot today, for the reason [`prompt_hook_command`]'s doc gives;
/// kept as its own predicate (rather than a string compare on a harness id
/// scattered across call sites) so the single fact lives in one place next
/// to the function that already carries it.
pub(crate) fn prompt_hook_output_is_honoured(harness: HarnessKind) -> bool {
    !matches!(harness, HarnessKind::Copilot)
}

/// Whether a harness gets the managed `SubagentStart` group: Claude Code
/// only. Codex keeps just the in-subagent silence of its existing hooks,
/// and Copilot is not covered. Install, the reconcile, uninstall's report
/// and `crystalline doctor` all ask this one predicate.
pub(crate) fn subagent_start_hook_applies(harness: HarnessKind) -> bool {
    matches!(harness, HarnessKind::ClaudeCode)
}

/// The `SessionStart` matcher: re-route on a fresh start, after `/clear` and
/// after a compaction. `resume` is deliberately excluded, since a resumed
/// transcript already carries the earlier routing block.
const SESSION_START_MATCHER: &str = "startup|clear|compact";

/// How long, in seconds, a harness waits for either hook command before
/// giving up on it. Both hooks finish in tens of milliseconds, so ten seconds
/// is generous headroom, not a real budget.
const HOOK_TIMEOUT_SECS: u64 = 10;

/// The `UserPromptSubmit` hook's own timeout, in seconds: it blocks the
/// person's prompt, and the hook bounds its own work at one second (Part G),
/// so five is headroom for a slow machine, not a budget - narrower than
/// [`HOOK_TIMEOUT_SECS`] on purpose.
const PROMPT_HOOK_TIMEOUT_SECS: u64 = 5;

/// The topical skills copied into every harness's skills folder, each as
/// `(folder name, embedded SKILL.md)`, derived from the shipped skill assets
/// in [`crystalline_core::SKILL_ASSETS`] by their `install_managed` flag. The
/// assets are embedded with `include_str!` so the binary is self-contained and
/// an install from a downloaded release carries the same skills a clone would.
/// `crystalline-intelligence` is deliberately not managed: it is the single
/// consolidated skill for Claude Desktop, which has no hooks and installs one
/// skill at a time. The MCP server serves the six managed skills regardless
/// (see [`crystalline_core::skills`]), and its pre-0.38 resource uri still
/// answers for all seven until 0.39.0; only installation is filtered here.
pub(crate) fn managed_skills() -> Vec<(&'static str, &'static str)> {
    crystalline_core::SKILL_ASSETS
        .iter()
        .filter(|s| s.install_managed)
        .map(|s| (s.name, s.content))
        .collect()
}

/// One managed skill as the reconcile sees it: [`managed_skills`] plus the
/// release that first shipped it ([`crystalline_core::SkillAsset::since`]),
/// which decides whether an upgrade may add the skill when it is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ManagedSkill {
    pub name: &'static str,
    pub content: &'static str,
    pub since: &'static str,
}

/// The managed skills with their first release, for [`reconcile_skills`].
pub(crate) fn managed_skill_set() -> Vec<ManagedSkill> {
    crystalline_core::SKILL_ASSETS
        .iter()
        .filter(|s| s.install_managed)
        .map(|s| ManagedSkill {
            name: s.name,
            content: s.content,
            since: s.since,
        })
        .collect()
}

/// Skill folder names shipped by past releases and no longer managed. When a
/// release drops or renames a managed skill, its old folder name is appended
/// here in the same change and never leaves the list, so install and the
/// session-start auto-reconcile can retire a leftover even when no receipt
/// records it (a zip-unpacked install, a lost state directory). The 0.13.0
/// rename of the consolidated Desktop skill to `crystalline-intelligence`
/// deliberately adds nothing here: that skill was never install-managed, so no
/// harness folder ever held its old name and there is nothing to retire.
pub(crate) const RETIRED_SKILLS: &[&str] = &[];

/// How a reconcile treats a managed skill whose file is missing: an explicit
/// `crystalline install` writes it (the user asked for a full install), the
/// session-start auto-reconcile respects what it reads as a deliberate
/// deletion and drops the skill from the receipt instead.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReconcileMode {
    Install,
    Auto,
}

/// How a harness stores its hooks: merged into a shared settings file it
/// does not own (the foreign-data-preserving group shape), written into a
/// dedicated file named for Crystalline (the flat Copilot entry shape), or
/// described by the harness's profile row (the profile harnesses).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum HooksStyle {
    Merged,
    Owned,
    Profile,
}

/// Which hook storage style a harness uses.
pub(crate) fn hooks_style(harness: HarnessKind) -> HooksStyle {
    match harness {
        HarnessKind::ClaudeCode | HarnessKind::Codex => HooksStyle::Merged,
        HarnessKind::Copilot => HooksStyle::Owned,
        HarnessKind::Cursor
        | HarnessKind::Kiro
        | HarnessKind::Gemini
        | HarnessKind::Qwen
        | HarnessKind::OpenCode => HooksStyle::Profile,
    }
}

/// The knobs `install` reads. `uninstall` takes its two flags directly, since
/// it has no skip options.
pub struct InstallOptions {
    /// Which harness to wire up.
    pub harness: HarnessKind,
    /// Target the current repository's harness config instead of this user's
    /// global one.
    pub project: bool,
    /// Skip the MCP registration.
    pub skip_mcp: bool,
    /// Skip the `SessionStart`, `Stop`, `UserPromptSubmit` and (Claude Code
    /// only) `SubagentStart` hooks.
    pub skip_hooks: bool,
    /// Skip copying the topical skills.
    pub skip_skills: bool,
}

// --- hook JSON entries -------------------------------------------------------

/// The managed `SessionStart` group: the routing command with the widened
/// matcher and the shared timeout.
fn session_start_group(command: &str) -> Value {
    json!({
        "matcher": SESSION_START_MATCHER,
        "hooks": [ { "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS } ],
    })
}

/// The managed `Stop` group: the nudge command with the shared timeout. A
/// `Stop` group carries no matcher (the event has no matchable subject).
fn stop_group(command: &str) -> Value {
    json!({
        "hooks": [ { "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS } ],
    })
}

/// The managed `UserPromptSubmit` group: the recall command with the hook's
/// own, narrower timeout. No matcher, like the `Stop` group - neither
/// harness reads one on this event.
fn prompt_group(command: &str) -> Value {
    json!({
        "hooks": [ { "type": "command", "command": command, "timeout": PROMPT_HOOK_TIMEOUT_SECS } ],
    })
}

/// The managed `SubagentStart` group: the `Stop` command, which answers a
/// `SubagentStart` payload with the subagent block and an older binary
/// ignores, with the prompt hook's narrow timeout, since it blocks the
/// spawn. No matcher, so every subagent type runs it.
fn subagent_start_group(command: &str) -> Value {
    json!({
        "hooks": [ { "type": "command", "command": command, "timeout": PROMPT_HOOK_TIMEOUT_SECS } ],
    })
}

// --- pure merge / remove algorithm -------------------------------------------

/// Which of the two managed commands a stored command string is, decided on
/// its leading words alone. The Copilot routing form extends
/// [`SESSION_START_COMMAND`], so it needs no arm of its own.
///
/// Ownership is deliberately broad: a command whose leading words are ours
/// runs our binary, whatever flags trail it, so it counts as present (no
/// duplicate is appended beside it) and it comes out on uninstall. Rewriting
/// one is the narrow question [`is_own_spelling`] answers.
fn managed_command_kind(command: &str) -> Option<ManagedCommand> {
    if extends_command(command, SESSION_START_COMMAND) {
        Some(ManagedCommand::SessionStart)
    } else if extends_command(command, STOP_COMMAND) {
        Some(ManagedCommand::Stop)
    } else if extends_command(command, PROMPT_COMMAND) {
        Some(ManagedCommand::Prompt)
    } else {
        None
    }
}

/// The three lifecycle commands `install` writes, as the identity a stored
/// command string is matched to.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ManagedCommand {
    SessionStart,
    Stop,
    Prompt,
}

/// Whether `command` is `base` itself or `base` followed by arguments: a
/// prefix that ends on a word boundary. The boundary is the whole point -
/// `crystalline hook stopwatch` shares every character of the nudge command
/// and is somebody else's hook, so a bare `starts_with` would claim it and
/// uninstall would carry it off.
pub(crate) fn extends_command(command: &str, base: &str) -> bool {
    command
        .strip_prefix(base)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// Whether `command` is a spelling this project itself has ever written, and
/// so one a newer binary may rewrite in place to the current spelling: a bare
/// base, the Copilot routing form, or any of those followed by `--harness
/// <id>` for an id this binary knows, and nothing else.
///
/// The split from [`managed_command_kind`] is where the foreign-data rule
/// lands in this file. A hand-written `crystalline prompt system --workspace
/// /repo` is ours by its leading words - counted present, removed on
/// uninstall - but it is not a spelling we wrote, so it is left
/// byte-identical instead of being rewritten into one that silently drops
/// the flag its author meant.
fn is_own_spelling(command: &str) -> bool {
    [
        SESSION_START_COMMAND_COPILOT,
        SESSION_START_COMMAND,
        STOP_COMMAND,
        PROMPT_COMMAND,
    ]
    .iter()
    .any(|base| match command.strip_prefix(base) {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix(" --harness ")
            .is_some_and(|id| HarnessKind::from_id(id).is_some()),
        None => false,
    })
}

/// Whether a single hook object is one Crystalline manages, by command string
/// alone: the routing command or the nudge command, in any spelling.
fn is_managed_hook(hook: &Value) -> bool {
    matches!(
        hook.get("command").and_then(Value::as_str),
        Some(c) if managed_command_kind(c).is_some()
    )
}

/// Whether a hook group's `hooks` array runs `command`, ignoring the group's
/// matcher and any flags trailing the command. This is the matcher-insensitive
/// presence test that lets a hand-written recipe count as already installed,
/// and the flag tolerance is what lets it recognize both an install written
/// before `--harness` existed and one written after it.
fn group_runs_command(group: &Value, command: &str) -> bool {
    group
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|hooks| {
            hooks.iter().any(|h| {
                h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|c| extends_command(c, command))
            })
        })
}

/// Whether a hook group contains any managed hook at all.
fn group_has_managed(group: &Value) -> bool {
    group
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|hooks| hooks.iter().any(is_managed_hook))
}

/// Whether the parsed settings root already runs `command` under `event`,
/// matcher-insensitively. The filesystem-free presence predicate that both
/// the install report and (in a later milestone) the doctor read from.
///
/// Ask it with a base constant, never with a command
/// [`managed_hook_commands`] built. The flag tolerance is directional: a
/// stored command may extend the one being asked for, never the other way
/// round. So probing with the parametrized spelling would stop matching a
/// bare stored entry and start reporting an existing install as absent, which
/// appends a duplicate beside it.
pub(crate) fn hook_present(root: &Map<String, Value>, event: &str, command: &str) -> bool {
    root.get("hooks")
        .and_then(Value::as_object)
        .and_then(|hooks| hooks.get(event))
        .and_then(Value::as_array)
        .is_some_and(|groups| groups.iter().any(|g| group_runs_command(g, command)))
}

/// Bring one event's managed hook up to `command`: rewrite the spelling of a
/// managed hook this project wrote, and append the managed group only when
/// the event runs no hook of ours at all. Returns whether the root changed.
///
/// Three outcomes, and the difference between them is the foreign-data rule.
/// A hook of ours in an older spelling is rewritten in place, which is what
/// makes an existing install heal itself on the first run of a new version.
/// A hook of ours in a spelling we never wrote (a hand-written recipe
/// carrying somebody's own flags) counts as present and is left exactly as it
/// is: no duplicate beside it, and not a character of it changed. Only an
/// event with no hook of ours gets the managed group appended, pushed onto
/// the end so foreign entries are never reordered.
///
/// A `hooks` value or an event value of an unexpected JSON type is left
/// entirely untouched (foreign data is never coerced), reported as no change,
/// and a command that is not one of ours is refused outright rather than
/// matching every foreign hook in the file.
///
/// Only the first hook of ours in the event is rewritten, which is the same
/// rule [`ensure_owned_entry`] follows: rewriting every one of them can bring
/// a second spelling up to a command that then runs beside the first. Where
/// the two sides part company is the cleanup. The owned file drops the
/// duplicate, because there the second entry was a spelling of ours that
/// produced nothing until the rewrite made it live. Here it does not: two
/// managed hooks of the same kind in one event can only be hand-written (an
/// install appends at most one, and only when the event runs none), and both
/// of them already ran before this rule existed. Deleting one would be new
/// data loss rather than a fix, so a later hook of ours is left exactly as
/// its author wrote it.
fn ensure_group(
    root: &mut Map<String, Value>,
    event: &str,
    command: &str,
    group: fn(&str) -> Value,
) -> bool {
    let Some(kind) = managed_command_kind(command) else {
        return false;
    };
    let hooks_entry = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(hooks) = hooks_entry.as_object_mut() else {
        return false;
    };
    let event_entry = hooks
        .entry(event)
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(groups) = event_entry.as_array_mut() else {
        return false;
    };
    let mut present = false;
    let mut changed = false;
    let mut ours_seen = false;
    for group_value in groups.iter_mut() {
        let Some(hooklist) = group_value.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        for hook in hooklist.iter_mut() {
            let Some(stored) = hook.get("command").and_then(Value::as_str) else {
                continue;
            };
            if managed_command_kind(stored) != Some(kind) {
                continue;
            }
            present = true;
            if ours_seen || !is_own_spelling(stored) {
                continue;
            }
            ours_seen = true;
            // Compared before it is assigned, so a file already carrying the
            // current spelling reports no change and a second install stays a
            // byte-identical no-op.
            if stored != command {
                hook["command"] = Value::String(command.to_string());
                changed = true;
            }
        }
    }
    if !present {
        groups.push(group(command));
        changed = true;
    }
    changed
}

/// Merge every managed hook group into the settings root, returning whether
/// anything changed. Idempotent: a root that already carries every command in
/// this harness's current spelling (under any matcher) is returned unchanged.
pub(crate) fn add_managed_hooks(root: &mut Map<String, Value>, harness: HarnessKind) -> bool {
    let [session_start, stop] = managed_hook_commands(harness);
    let mut changed = false;
    changed |= ensure_group(root, "SessionStart", &session_start, session_start_group);
    changed |= ensure_group(root, "Stop", &stop, stop_group);
    if let Some(prompt) = prompt_hook_command(harness) {
        changed |= ensure_group(root, "UserPromptSubmit", &prompt, prompt_group);
    }
    if subagent_start_hook_applies(harness) {
        changed |= ensure_group(root, "SubagentStart", &stop, subagent_start_group);
    }
    changed
}

/// Remove every managed hook from the settings root, returning whether
/// anything changed. Managed hook objects are dropped from every event's
/// groups; a group we empty of its last hook is pruned, an event array we
/// empty of its last group is pruned and the `hooks` object is pruned once it
/// holds nothing. A group that keeps a foreign hook survives with only that
/// foreign hook, and an untouched event or foreign empty structure is left
/// exactly as it was.
pub(crate) fn remove_managed_hooks(root: &mut Map<String, Value>) -> bool {
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else {
        return false;
    };
    let mut changed = false;
    let events: Vec<String> = hooks.keys().cloned().collect();
    for event in events {
        // Confirm the event value is an array carrying a managed hook right
        // here, before any removal or mutation, so a foreign event value (a
        // non-array, or an array of only foreign groups, even an empty one) is
        // never disturbed and the safety check sits at the mutation site.
        let Some(groups) = hooks.get(&event).and_then(Value::as_array) else {
            continue;
        };
        if !groups.iter().any(group_has_managed) {
            continue;
        }
        changed = true;
        let Some(Value::Array(groups)) = hooks.remove(&event) else {
            continue;
        };
        let mut kept = Vec::with_capacity(groups.len());
        for mut group in groups {
            if !group_has_managed(&group) {
                kept.push(group);
                continue;
            }
            if let Some(hooklist) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                hooklist.retain(|h| !is_managed_hook(h));
                if !hooklist.is_empty() {
                    kept.push(group);
                }
            }
        }
        if !kept.is_empty() {
            hooks.insert(event, Value::Array(kept));
        }
    }
    let hooks_now_empty = hooks.is_empty();
    if changed && hooks_now_empty {
        root.remove("hooks");
    }
    changed
}

// --- Copilot-owned hooks file --------------------------------------------------

/// One managed flat entry in the Copilot-owned hooks file. PascalCase event
/// names select Copilot's VS Code compatible payloads (snake_case fields),
/// the same shape Claude Code and Codex send, so `crystalline hook stop`
/// reads all three harnesses' payloads with one parser (what it answers with
/// is the part that varies, and the `--harness` flag on the command is what
/// tells it which). `command` is Copilot's
/// cross-platform field and `timeoutSec` its spelling of the shared timeout,
/// which the caller supplies so the `UserPromptSubmit` entry can carry its
/// own, narrower [`PROMPT_HOOK_TIMEOUT_SECS`] instead of
/// [`HOOK_TIMEOUT_SECS`].
fn owned_entry(command: &str, timeout: u64) -> Value {
    json!({ "type": "command", "command": command, "timeoutSec": timeout })
}

/// Whether a flat entry is one Crystalline manages, by its `command` string,
/// in any spelling. The plain routing command (without `--format copilot`) is
/// claimed too: in a Copilot hooks file its text output would be silently
/// dropped, so a hand-written plain entry is broken and ours to repair or
/// remove.
fn is_managed_owned_entry(entry: &Value) -> bool {
    matches!(
        entry.get("command").and_then(Value::as_str),
        Some(c) if managed_command_kind(c).is_some()
    )
}

/// Whether the parsed settings root carries the harness's managed hook for
/// `event`, dispatching on the harness's hooks style. The one presence
/// predicate `doctor` calls, so it never learns either file shape itself.
pub(crate) fn harness_hook_present(
    harness: HarnessKind,
    root: &Map<String, Value>,
    event: &str,
    command: &str,
) -> bool {
    match hooks_style(harness) {
        HooksStyle::Merged => hook_present(root, event, command),
        HooksStyle::Owned => owned_hook_present(root, event, command),
        // Profile hooks are not wired yet, so none can be present.
        HooksStyle::Profile => false,
    }
}

/// Whether the parsed owned file already runs `command` under `event`,
/// matching each flat entry's `command` field on its leading words so both an
/// install written before `--harness` existed and one written after it read as
/// present. Also the doctor's presence predicate for the owned style.
///
/// Asking for the Copilot routing form still means the Copilot routing form: a
/// plain `crystalline prompt system` does not extend it, so an owned file
/// carrying only the plain entry is correctly reported as not yet carrying the
/// envelope-producing one.
pub(crate) fn owned_hook_present(root: &Map<String, Value>, event: &str, command: &str) -> bool {
    root.get("hooks")
        .and_then(Value::as_object)
        .and_then(|hooks| hooks.get(event))
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries.iter().any(|e| {
                e.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|c| extends_command(c, command))
            })
        })
}

/// Bring one event's managed flat entry up to `command`, appending it only
/// when the event carries no entry of ours at all. Exactly the contract
/// [`ensure_group`] follows, entry for group: a spelling this project wrote is
/// rewritten in place, a spelling somebody else wrote is left alone and
/// counted present, and a `hooks` value or event value of an unexpected JSON
/// type is left entirely untouched, reported as no change. Both sides go
/// through the same rule so the owned file and the merged file can never
/// disagree about what is already installed.
///
/// Exactly one entry of ours survives per event. A file carrying two
/// spellings we wrote for the same event - reachable by hand, and reachable
/// for real in a Copilot file holding both the plain routing entry and the
/// `--format copilot` one - keeps the first and drops the rest. Rewriting
/// every one of them instead would leave two entries running the same
/// command, and Copilot would inject the routing block twice per session:
/// the plain entry used to produce output Copilot dropped on the floor, so
/// bringing it up to the current spelling is what would make the second copy
/// live. Only spellings we wrote are dropped, never a hand-written variant
/// carrying somebody's own flags, which is counted present and left exactly
/// as it is.
fn ensure_owned_entry(
    root: &mut Map<String, Value>,
    event: &str,
    command: &str,
    timeout: u64,
) -> bool {
    let Some(kind) = managed_command_kind(command) else {
        return false;
    };
    let hooks_entry = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(hooks) = hooks_entry.as_object_mut() else {
        return false;
    };
    let event_entry = hooks
        .entry(event)
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(entries) = event_entry.as_array_mut() else {
        return false;
    };
    // Presence stays a question about the kind, never about the spelling, so
    // an event carrying only a hand-written variant of ours is present and
    // gets nothing appended beside it.
    let mut present = false;
    let mut ours: Vec<usize> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let Some(stored) = entry.get("command").and_then(Value::as_str) else {
            continue;
        };
        if managed_command_kind(stored) != Some(kind) {
            continue;
        }
        present = true;
        if is_own_spelling(stored) {
            ours.push(i);
        }
    }
    let mut changed = false;
    if let Some(&first) = ours.first() {
        // Compared before it is assigned, so a file already carrying the
        // current spelling reports no change and a second install stays a
        // byte-identical no-op.
        if entries[first].get("command").and_then(Value::as_str) != Some(command) {
            entries[first]["command"] = Value::String(command.to_string());
            changed = true;
        }
        // A dropped entry may be the only one carrying a timeout, and the
        // shape this really happens in is the one above: a Copilot file
        // holding the plain routing entry first and the `--format copilot`
        // one second, where the second is the entry with `timeoutSec` on it.
        // The survivor is about to run that entry's command, so it inherits
        // that entry's timeout rather than falling back to Copilot's own
        // default. A timeout already on the survivor is somebody's own answer
        // and is left exactly as it is, and a set of dropped entries that
        // carried none loses nothing and gains nothing.
        if entries[first].get("timeoutSec").is_none()
            && let Some(inherited) = ours[1..]
                .iter()
                .find_map(|&i| entries[i].get("timeoutSec").cloned())
        {
            entries[first]["timeoutSec"] = inherited;
            changed = true;
        }
        // Reverse order, so each removal leaves the indexes below it valid.
        for &i in ours[1..].iter().rev() {
            entries.remove(i);
            changed = true;
        }
    }
    if !present {
        entries.push(owned_entry(command, timeout));
        changed = true;
    }
    changed
}

/// Merge the managed entries plus the file's `version` marker into the owned
/// root, returning whether anything changed. Idempotent like
/// [`add_managed_hooks`]. `version` is only ever written when absent, so a
/// value a person set by hand is not fought over.
pub(crate) fn add_owned_hooks(root: &mut Map<String, Value>, harness: HarnessKind) -> bool {
    let [session_start, stop] = managed_hook_commands(harness);
    let mut changed = false;
    if !root.contains_key("version") {
        root.insert("version".to_string(), json!(1));
        changed = true;
    }
    changed |= ensure_owned_entry(root, "SessionStart", &session_start, HOOK_TIMEOUT_SECS);
    changed |= ensure_owned_entry(root, "Stop", &stop, HOOK_TIMEOUT_SECS);
    if let Some(prompt) = prompt_hook_command(harness) {
        changed |= ensure_owned_entry(root, "UserPromptSubmit", &prompt, PROMPT_HOOK_TIMEOUT_SECS);
    }
    changed
}

/// Strip every managed flat entry from the owned root, pruning an event
/// array emptied of its last entry and the `hooks` object once it holds
/// nothing, returning whether anything changed. Entries a person added into
/// our file survive, like any foreign data.
pub(crate) fn remove_owned_hooks(root: &mut Map<String, Value>) -> bool {
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else {
        return false;
    };
    let mut changed = false;
    let events: Vec<String> = hooks.keys().cloned().collect();
    for event in events {
        let Some(entries) = hooks.get_mut(&event).and_then(Value::as_array_mut) else {
            continue;
        };
        let before = entries.len();
        entries.retain(|e| !is_managed_owned_entry(e));
        if entries.len() == before {
            continue;
        }
        changed = true;
        if entries.is_empty() {
            hooks.remove(&event);
        }
    }
    if changed && hooks.is_empty() {
        root.remove("hooks");
    }
    changed
}

// --- settings file IO --------------------------------------------------------

/// Read a settings file into its top-level object. A missing file is the empty
/// object (the merge builds it from scratch); a present file that is not valid
/// JSON, or is valid JSON but not an object, is a hard error naming the path,
/// so a file this process does not understand is never overwritten. Reused by
/// `doctor`, which reads the same file read-only to check for a parse error
/// and to test hook presence via [`hook_present`], never duplicating this
/// parsing logic.
pub(crate) fn read_settings(path: &Path) -> anyhow::Result<Map<String, Value>> {
    match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(anyhow::anyhow!("could not read {}: {e}", path.display())),
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes).map_err(|e| {
                anyhow::anyhow!(
                    "{} is not valid JSON and was left unchanged: {e}",
                    path.display()
                )
            })?;
            match value {
                Value::Object(map) => Ok(map),
                _ => Err(anyhow::anyhow!(
                    "{} does not contain a JSON object and was left unchanged",
                    path.display()
                )),
            }
        }
    }
}

/// Write a settings object back atomically, pretty-printed with a trailing
/// newline. Only ever called when the merge or removal actually changed the
/// object, so a re-run that changed nothing never rewrites (and never
/// reformats) the file.
fn write_settings(path: &Path, root: &Map<String, Value>) -> anyhow::Result<()> {
    let mut text = serde_json::to_string_pretty(&Value::Object(root.clone()))?;
    text.push('\n');
    config::save_bytes(path, text.as_bytes())?;
    Ok(())
}

// --- MCP registration (shell-outs, never fatal) ------------------------------

/// The command and arguments the registered MCP server runs: this binary's
/// own `mcp` verb, told which harness it is serving.
///
/// The `--harness` flag is what makes the skill-surface decision per harness
/// rather than per machine. The spawned process reads it, asks this machine's
/// install receipt whether that harness has session hooks wired, and withholds
/// the skill surface and the second copy of the routing block when it does.
/// The receipt alone could only answer "is anything onboarded here".
fn mcp_server_command(harness: HarnessKind) -> Vec<String> {
    ["crystalline", "mcp", "--harness", harness.id()]
        .into_iter()
        .map(String::from)
        .collect()
}

/// The `mcp add` argument vector for a harness. Claude Code takes an explicit
/// `--scope`; Codex and Copilot register MCP servers per user only, so
/// `--project` still lands globally (called out in the printed notice).
///
/// **Every arm emits `--` before the command.** Codex and Copilot always did.
/// The Claude Code arm did not, and passed `crystalline mcp` as bare trailing
/// positionals, which worked only because the command carried no flags of its
/// own: the Claude Code documentation is explicit that "without `--`, Claude
/// Code would try to parse the server's flags [...] as its own options", so
/// `--harness` appended there would have been eaten by `claude mcp add`.
/// Verified against `claude` 2.1.228 before this was written: adding a probe
/// entry with `--scope user -- crystalline mcp --harness claude-code` and
/// reading it back gives `Command: crystalline`, `Args: mcp --harness
/// claude-code`.
fn mcp_add_args(harness: HarnessKind, project: bool) -> Vec<String> {
    let mut args: Vec<String> = match harness {
        HarnessKind::ClaudeCode => {
            let scope = if project { "project" } else { "user" };
            ["mcp", "add", "crystalline", "--scope", scope, "--"]
                .into_iter()
                .map(String::from)
                .collect()
        }
        // The same stdio form for both, matched together but kept apart from
        // the Claude Code arm above, which is the one that takes a scope.
        HarnessKind::Codex | HarnessKind::Copilot => ["mcp", "add", "crystalline", "--"]
            .into_iter()
            .map(String::from)
            .collect(),
        // Never reached: the profile harnesses get their MCP entry written
        // into a JSON file, never through `mcp add`. The plain stdio form
        // stands in so the function stays total.
        HarnessKind::Cursor
        | HarnessKind::Kiro
        | HarnessKind::Gemini
        | HarnessKind::Qwen
        | HarnessKind::OpenCode => ["mcp", "add", "crystalline", "--"]
            .into_iter()
            .map(String::from)
            .collect(),
    };
    args.extend(mcp_server_command(harness));
    args
}

/// The version-skew guard for the hooks: they run whatever `crystalline` the
/// PATH resolves at hook time, which is not necessarily the binary running
/// this install. An older PATH binary without the `hook` verb exits 2 on
/// every Stop event, which a harness reads as "block the stop" - a real
/// footgun, so a mismatch earns a notice. `None` when the PATH binary
/// matches this one; a notice string otherwise (missing, unresponsive or a
/// different version).
pub(crate) fn path_binary_notice() -> Option<String> {
    let mine = env!("CARGO_PKG_VERSION");
    match std::process::Command::new("crystalline")
        .arg("--version")
        .output()
    {
        Err(_) => Some(
            "The hooks run `crystalline` from your PATH, but none was found there. Put this binary on the PATH or the hooks will fail."
                .to_string(),
        ),
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            // `--version` now answers three lines (copyright, license,
            // source); only the first one carries the version to compare, so
            // take that line before stripping the `crystalline ` prefix -
            // trimming the whole string first would fold all three lines
            // into one and this could never match.
            let version = stdout
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .strip_prefix("crystalline ")
                .unwrap_or("");
            if !out.status.success() || version.is_empty() {
                Some(
                    "The hooks run `crystalline` from your PATH, but it did not answer --version. Check which binary the PATH resolves."
                        .to_string(),
                )
            } else if version != mine {
                Some(format!(
                    "The hooks run `crystalline` from your PATH, which is version {version}, not this binary's {mine}. Upgrade the installed crystalline (or adjust the PATH) so the hooks find the verbs they need."
                ))
            } else {
                None
            }
        }
    }
}

/// One MCP registration as a harness CLI reports it back.
#[derive(Debug, PartialEq, Eq)]
struct StoredMcpEntry {
    /// The scope the CLI says the entry lives in, lowercased.
    scope: String,
    /// The transport the entry declares (`stdio`, `http`, ...).
    transport: String,
    /// The executable the entry launches.
    command: String,
    /// Its arguments, whitespace split (which is all the CLI gives back).
    args: Vec<String>,
    /// The lines of its environment block, one `KEY=value` per entry.
    ///
    /// Carried purely so a non-empty block can refuse the repair. It must
    /// never be *reproduced*: `mcp add` would need each pair back as `-e
    /// KEY=value`, and a value containing whitespace has already been mangled
    /// by the same space joining that flattens `Args:`.
    env: Vec<String>,
}

/// The field labels `claude mcp get` prints, so a line that is not one of them
/// can be recognized as the *content* of the block it follows rather than
/// mistaken for a field.
///
/// Read off live output rather than imagined: a stdio entry prints `Scope`,
/// `Status` (plus `Issue` when it failed to connect), `Type`, `Command`,
/// `Args` and `Environment`; an http entry prints `Scope`, `Status`, `Type`,
/// `URL` and `Headers`.
const CLAUDE_MCP_GET_LABELS: [&str; 9] = [
    "Scope",
    "Status",
    "Issue",
    "Type",
    "Command",
    "Args",
    "Environment",
    "URL",
    "Headers",
];

/// Parse `claude mcp get crystalline` output into the stored entry.
///
/// The format is prose and undocumented, so this is deliberately strict: any
/// shape it does not recognize returns `None`, and [`mcp_repair`] then leaves
/// the entry alone. Measured against `claude` 2.1.228:
///
/// ```text
/// crystalline:
///   Scope: User config (available in all your projects)
///   Status: ✔ Connected
///   Type: stdio
///   Command: crystalline
///   Args: mcp --harness claude-code
///   Environment:
///     CRYSTALLINE_SKILLS_SERVE=true
///     FOO=bar
///
/// To remove this server, run: claude mcp remove crystalline -s user
/// ```
///
/// **Every field the command prints is parsed, and that is a rule rather than
/// tidiness.** A parser narrower than its input reads a customised entry as a
/// plain one: the environment block above was originally skipped, so an entry
/// carrying it matched the flagless command exactly and the repair would have
/// removed and re-added it, destroying the user's environment with no message.
/// So whenever this format grows a field, it is parsed here first and turned
/// into a refusal, never ignored.
///
/// Three properties worth stating because they decide the rest of the repair.
/// `Args:` is **space joined**, so any quoting a user applied is already lost
/// and an argument containing a space cannot be recovered - which is one more
/// reason a command that does not match exactly is left alone rather than
/// rewritten. The command **exits 0 even for an entry it could not connect
/// to**, so nothing about content may be read from the exit status. And an
/// http entry prints `URL:`/`Headers:` and no `Command:`/`Args:` at all, so it
/// leaves this function as `None` rather than as a half-read stdio entry.
fn parse_claude_mcp_get(stdout: &str) -> Option<StoredMcpEntry> {
    let mut scope = None;
    let mut transport = None;
    let mut command = None;
    let mut args = None;
    let mut env: Vec<String> = Vec::new();
    // The environment block is the indented content that follows the
    // `Environment:` label, ending at the first blank line or the next known
    // field label. Anything unrecognized inside it counts as content, so an
    // unfamiliar shape refuses the repair instead of being skipped.
    let mut in_env = false;
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            in_env = false;
            continue;
        }
        let is_field = line
            .split_once(':')
            .is_some_and(|(label, _)| CLAUDE_MCP_GET_LABELS.contains(&label));
        if in_env && !is_field {
            env.push(line.to_string());
            continue;
        }
        in_env = false;
        if let Some(rest) = line.strip_prefix("Scope:") {
            scope = Some(rest.trim().to_ascii_lowercase());
        } else if let Some(rest) = line.strip_prefix("Type:") {
            transport = Some(rest.trim().to_ascii_lowercase());
        } else if let Some(rest) = line.strip_prefix("Command:") {
            command = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("Args:") {
            args = Some(
                rest.split_whitespace()
                    .map(String::from)
                    .collect::<Vec<String>>(),
            );
        } else if let Some(rest) = line.strip_prefix("Environment:") {
            in_env = true;
            if !rest.trim().is_empty() {
                env.push(rest.trim().to_string());
            }
        }
    }
    Some(StoredMcpEntry {
        scope: scope?,
        transport: transport?,
        command: command?,
        args: args?,
        env,
    })
}

/// What `install` should do about a registration that is already there.
#[derive(Debug, PartialEq, Eq)]
enum McpRepair {
    /// It already runs what we would register: nothing to do.
    UpToDate,
    /// It is ours and runs the old flagless command: remove and re-add.
    Repair,
    /// Not ours to touch. The entry stays exactly as it is and the user is
    /// shown the command that would change it.
    LeaveAlone,
}

/// Decide from a read-back entry, without touching anything.
///
/// **The rules are refusals, and the default branch is one of them.**
///
/// - A command or argument vector that is neither what we write today nor the
///   flagless one we used to write is somebody's customisation: a different
///   binary path, a wrapper, an extra flag. Overwriting it to deliver a
///   context optimisation would be its own defect, and the cost of leaving it
///   is that the surface stays served, which is the safe direction.
/// - **A scope other than the one we would write is never repaired**, because
///   the repair is remove-then-add and `mcp add` writes the scope we pass:
///   repairing a user-placed local entry would silently migrate it. `mcp get`
///   does print the scope (verified on `claude` 2.1.228, `Scope: User config
///   (available in all your projects)`), so this is decidable rather than
///   guessed - and when the scope line is a shape we do not recognize, that is
///   again a refusal.
/// - **A non-empty environment block is never repaired.** The repair is
///   remove-then-add and the add carries no `-e` pairs, so it would delete
///   whatever the user had set with no message at all. Reproducing the block
///   is not the answer either: `mcp get` prints it after the same space
///   joining that flattens `Args:`, so a value containing whitespace cannot be
///   handed back faithfully.
/// - **A transport other than stdio is never repaired.** An http entry names
///   the same server by url; it is not the command this install writes and has
///   no `--harness` to gain.
fn mcp_repair(stored: &StoredMcpEntry, harness: HarnessKind, project: bool) -> McpRepair {
    let want = mcp_server_command(harness);
    let (want_command, want_args) = want.split_first().expect("the command is never empty");
    // The flagless form every registration written before `--harness` existed
    // carries: the same command with the two flag tokens removed.
    let legacy_args: Vec<String> = want_args
        .iter()
        .take_while(|a| a.as_str() != "--harness")
        .cloned()
        .collect();

    let scope_ok = match harness {
        // Only Claude Code takes a scope at all; the other two register per
        // user with no scope concept, so there is nothing to migrate.
        HarnessKind::ClaudeCode => {
            let wanted = if project {
                "project config"
            } else {
                "user config"
            };
            stored.scope.starts_with(wanted)
        }
        HarnessKind::Codex | HarnessKind::Copilot => true,
        // Never reached: `read_back_mcp` reads only Claude Code's entry.
        HarnessKind::Cursor
        | HarnessKind::Kiro
        | HarnessKind::Gemini
        | HarnessKind::Qwen
        | HarnessKind::OpenCode => true,
    };
    if !scope_ok
        || stored.transport != "stdio"
        || !stored.env.is_empty()
        || stored.command != *want_command
    {
        return McpRepair::LeaveAlone;
    }
    if stored.args == want_args {
        McpRepair::UpToDate
    } else if stored.args == legacy_args {
        McpRepair::Repair
    } else {
        McpRepair::LeaveAlone
    }
}

/// Read an existing registration back, for the harnesses whose `mcp get`
/// format has actually been verified. `None` means "we cannot see what is
/// there", which is a refusal to repair rather than a licence to overwrite.
///
/// Only Claude Code is verified: neither `codex` nor `copilot` was installed
/// on any machine this was built against, so their output shape is unknown and
/// an existing entry of theirs is left exactly as it is.
fn read_back_mcp(harness: HarnessKind) -> Option<StoredMcpEntry> {
    if harness != HarnessKind::ClaudeCode {
        return None;
    }
    match run_harness_cli_capture(harness, &["mcp", "get", "crystalline"]) {
        CliCapture::Ok { stdout } => parse_claude_mcp_get(&stdout),
        CliCapture::Failed | CliCapture::NotFound => None,
    }
}

/// Register the MCP server: check presence with `mcp get` first, then `mcp
/// add`. A missing CLI or a failing add never aborts the install; it records
/// the command to run by hand instead. The manual command always shows the
/// harness's own plain CLI form, whatever candidate actually ran.
///
/// # Repairing an entry that predates `--harness`
///
/// A rerun used to stop at "already registered" and never look inside, which
/// would have left every machine installed before this change running a
/// flagless `crystalline mcp` for ever: the server could not identify its
/// harness, so it would serve the skill surface and a second copy of the
/// routing block to a session whose own hook already delivered one. So an
/// existing entry is now read back and re-registered when it runs the command
/// we used to write.
///
/// **Repair in place or not at all**, which is why the read-back matters more
/// than the write: remove-then-add is the only order these CLIs support, so
/// anything we cannot positively identify as our own, in the scope we would
/// write, is reported and left alone. An unreadable or unparseable read-back
/// **never removes**.
///
/// The window between the remove and the add is unavoidable and self-heals: a
/// process that dies inside it leaves no entry, and the next run finds nothing
/// and adds cleanly. The state where the remove succeeded and the add failed
/// is reported as its own status, because at that moment the user has no
/// registration at all and a generic "registration failed" would not say so.
fn install_mcp(harness: HarnessKind, project: bool) -> McpReport {
    let add_args = mcp_add_args(harness, project);
    let manual = format!("{} {}", harness.cli(), add_args.join(" "));
    // What a user must run when an entry is already there. A bare `mcp add`
    // would not do: these CLIs refuse a same-name add outright (`claude mcp
    // add crystalline` on an existing name exits 1 with "already exists"), so
    // a printed command has to remove first or it cannot succeed as printed.
    let manual_replace = format!("{} && {manual}", mcp_remove_command(harness, project));

    match run_harness_cli(harness, &["mcp", "get", "crystalline"]) {
        CliRun::NotFound => return McpReport::new("cli-missing", Some(manual)),
        CliRun::Ok => {
            let repair = read_back_mcp(harness)
                .map(|stored| mcp_repair(&stored, harness, project))
                // Unread or unparseable: report what is there and touch
                // nothing.
                .unwrap_or(McpRepair::LeaveAlone);
            match repair {
                McpRepair::UpToDate => return McpReport::new("already-present", None),
                McpRepair::LeaveAlone => {
                    return McpReport::new("already-present-customised", Some(manual_replace));
                }
                McpRepair::Repair => {
                    let remove_args = mcp_remove_args(harness, project);
                    let remove_ref: Vec<&str> = remove_args.iter().map(String::as_str).collect();
                    match run_harness_cli(harness, &remove_ref) {
                        CliRun::Ok => {}
                        // The remove itself failed, so the working entry is
                        // still in place: report it as present rather than
                        // alarming the user about a state that did not happen.
                        CliRun::Failed | CliRun::NotFound => {
                            return McpReport::new(
                                "already-present-customised",
                                Some(manual_replace),
                            );
                        }
                    }
                    let add_ref: Vec<&str> = add_args.iter().map(String::as_str).collect();
                    return match run_harness_cli(harness, &add_ref) {
                        CliRun::Ok => McpReport::new("repaired", None),
                        // The loud arm: the old entry is gone and the new one
                        // did not land, so right now there is no registration.
                        // The plain add, deliberately: the remove above
                        // succeeded, so there is no entry left to collide with
                        // and a remove-first command would fail on nothing.
                        CliRun::Failed | CliRun::NotFound => {
                            McpReport::new("repair-failed", Some(manual))
                        }
                    };
                }
            }
        }
        CliRun::Failed => {}
    }

    let add_ref: Vec<&str> = add_args.iter().map(String::as_str).collect();
    match run_harness_cli(harness, &add_ref) {
        CliRun::NotFound => McpReport::new("cli-missing", Some(manual)),
        CliRun::Ok => McpReport::new("registered", None),
        CliRun::Failed => McpReport::new("failed", Some(manual)),
    }
}

/// The `mcp remove` argument vector, scoped the same way the add is: the
/// removal half of a repair must name the scope it is removing from, or the
/// CLI takes whichever scope happens to hold the name.
fn mcp_remove_args(harness: HarnessKind, project: bool) -> Vec<String> {
    let args: Vec<&str> = match harness {
        HarnessKind::ClaudeCode => {
            let scope = if project { "project" } else { "user" };
            vec!["mcp", "remove", "crystalline", "--scope", scope]
        }
        HarnessKind::Codex | HarnessKind::Copilot => vec!["mcp", "remove", "crystalline"],
        // Never reached: the profile harnesses get their MCP entry removed
        // from a JSON file, never through `mcp remove`.
        HarnessKind::Cursor
        | HarnessKind::Kiro
        | HarnessKind::Gemini
        | HarnessKind::Qwen
        | HarnessKind::OpenCode => {
            vec!["mcp", "remove", "crystalline"]
        }
    };
    args.into_iter().map(String::from).collect()
}

/// The removal spelled as a person would type it, for the hint printed when
/// the harness CLI is missing: the command we would have run, scope included.
fn mcp_remove_command(harness: HarnessKind, project: bool) -> String {
    format!(
        "{} {}",
        harness.cli(),
        mcp_remove_args(harness, project).join(" ")
    )
}

/// Deregister the MCP server, tolerantly: a missing CLI records the manual
/// command, a non-zero exit is read as already gone.
///
/// Scoped like every other half of this pair. The bare form this used to run
/// removes from whichever scope happens to hold the name, so an uninstall of a
/// project install standing beside a user install could take the user's
/// registration and leave the project's - the removal doing the opposite of
/// what was asked, in both directions.
fn uninstall_mcp(harness: HarnessKind, project: bool) -> McpReport {
    let manual = mcp_remove_command(harness, project);
    let args = mcp_remove_args(harness, project);
    let args_ref: Vec<&str> = args.iter().map(String::as_str).collect();
    match run_harness_cli(harness, &args_ref) {
        CliRun::NotFound => McpReport::new("cli-missing", Some(manual)),
        CliRun::Ok => McpReport::new("removed", None),
        CliRun::Failed => McpReport::new("not-present", None),
    }
}

// --- hooks install / uninstall -----------------------------------------------

/// Install the managed hooks for a harness, dispatching on its storage
/// style.
fn install_hooks(harness: HarnessKind, path: &Path) -> anyhow::Result<HooksReport> {
    match hooks_style(harness) {
        HooksStyle::Merged => install_merged_hooks(harness, path),
        HooksStyle::Owned => install_owned_hooks(harness, path),
        // The hook file comes from the profile row, not from `path`.
        HooksStyle::Profile => install_profile::install_hook_report(harness),
    }
}

/// Remove the managed hooks for a harness, dispatching on its storage style.
fn uninstall_hooks(harness: HarnessKind, path: &Path) -> anyhow::Result<HooksReport> {
    match hooks_style(harness) {
        HooksStyle::Merged => uninstall_merged_hooks(harness, path),
        HooksStyle::Owned => uninstall_owned_hooks(path),
        // The hook file comes from the profile row, not from `path`.
        HooksStyle::Profile => install_profile::uninstall_hook_report(harness),
    }
}

/// Merge the managed hooks into the shared settings file, writing only on
/// change.
fn install_merged_hooks(harness: HarnessKind, path: &Path) -> anyhow::Result<HooksReport> {
    let mut root = read_settings(path)?;
    // Asked with the base spelling, so a hook an older release wrote reports
    // as already present rather than as freshly added: what the rewrite below
    // changes is how it is spelled, not whether it is there.
    let had_session_start = hook_present(&root, "SessionStart", SESSION_START_COMMAND);
    let had_stop = hook_present(&root, "Stop", STOP_COMMAND);
    let had_prompt = hook_present(&root, "UserPromptSubmit", PROMPT_COMMAND);
    let had_subagent_start = hook_present(&root, "SubagentStart", STOP_COMMAND);
    let changed = add_managed_hooks(&mut root, harness);
    if changed {
        write_settings(path, &root)?;
    }
    Ok(HooksReport {
        path: Some(path.display().to_string()),
        session_start: if had_session_start {
            "already-present"
        } else {
            "added"
        },
        stop: Some(if had_stop { "already-present" } else { "added" }),
        prompt: prompt_hook_command(harness).map(|_| {
            if had_prompt {
                "already-present"
            } else {
                "added"
            }
        }),
        subagent_start: subagent_start_hook_applies(harness).then_some(if had_subagent_start {
            "already-present"
        } else {
            "added"
        }),
        written: changed,
    })
}

/// Remove the managed hooks from the shared settings file, writing only on
/// change.
fn uninstall_merged_hooks(harness: HarnessKind, path: &Path) -> anyhow::Result<HooksReport> {
    let mut root = read_settings(path)?;
    let had_session_start = hook_present(&root, "SessionStart", SESSION_START_COMMAND);
    let had_stop = hook_present(&root, "Stop", STOP_COMMAND);
    let had_prompt = hook_present(&root, "UserPromptSubmit", PROMPT_COMMAND);
    let had_subagent_start = hook_present(&root, "SubagentStart", STOP_COMMAND);
    let changed = remove_managed_hooks(&mut root);
    if changed {
        write_settings(path, &root)?;
    }
    Ok(HooksReport {
        path: Some(path.display().to_string()),
        session_start: if had_session_start {
            "removed"
        } else {
            "absent"
        },
        stop: Some(if had_stop { "removed" } else { "absent" }),
        // No harness argument here, but every merged-style harness (Claude
        // Code, Codex) supports the prompt hook today, so this is `Some`
        // whenever the merged path runs at all.
        prompt: Some(if had_prompt { "removed" } else { "absent" }),
        // A hand-written entry under another harness still comes out, so it
        // is reported wherever one was found.
        subagent_start: (subagent_start_hook_applies(harness) || had_subagent_start).then_some(
            if had_subagent_start {
                "removed"
            } else {
                "absent"
            },
        ),
        written: changed,
    })
}

/// Write the managed entries into the Copilot-owned hooks file, writing only
/// on change. The file is Crystalline's by name, but an unparseable one is
/// still a hard error naming the path rather than an overwrite: a person may
/// have edited it.
fn install_owned_hooks(harness: HarnessKind, path: &Path) -> anyhow::Result<HooksReport> {
    let mut root = read_settings(path)?;
    let had_session_start =
        owned_hook_present(&root, "SessionStart", SESSION_START_COMMAND_COPILOT);
    let had_stop = owned_hook_present(&root, "Stop", STOP_COMMAND);
    let had_prompt = owned_hook_present(&root, "UserPromptSubmit", PROMPT_COMMAND);
    let changed = add_owned_hooks(&mut root, harness);
    if changed {
        write_settings(path, &root)?;
    }
    Ok(HooksReport {
        path: Some(path.display().to_string()),
        session_start: if had_session_start {
            "already-present"
        } else {
            "added"
        },
        stop: Some(if had_stop { "already-present" } else { "added" }),
        prompt: prompt_hook_command(harness).map(|_| {
            if had_prompt {
                "already-present"
            } else {
                "added"
            }
        }),
        subagent_start: None,
        written: changed,
    })
}

/// Strip the managed entries from the Copilot-owned hooks file. Install
/// created the file, so once nothing but the version marker remains it is an
/// empty husk that would read as installed forever and is deleted outright,
/// its hooks folder pruned when that leaves it empty. Anything a person
/// added into the file keeps it alive via a rewrite instead, like any
/// foreign data.
fn uninstall_owned_hooks(path: &Path) -> anyhow::Result<HooksReport> {
    let mut root = read_settings(path)?;
    let had_session_start =
        owned_hook_present(&root, "SessionStart", SESSION_START_COMMAND_COPILOT);
    let had_stop = owned_hook_present(&root, "Stop", STOP_COMMAND);
    let had_prompt = owned_hook_present(&root, "UserPromptSubmit", PROMPT_COMMAND);
    let changed = remove_owned_hooks(&mut root);
    if changed {
        if root.keys().all(|k| k == "version") {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(anyhow::anyhow!("could not remove {}: {e}", path.display()));
                }
            }
            if let Some(dir) = path.parent()
                && let Ok(mut entries) = std::fs::read_dir(dir)
                && entries.next().is_none()
            {
                let _ = std::fs::remove_dir(dir);
            }
        } else {
            write_settings(path, &root)?;
        }
    }
    Ok(HooksReport {
        path: Some(path.display().to_string()),
        session_start: if had_session_start {
            "removed"
        } else {
            "absent"
        },
        stop: Some(if had_stop { "removed" } else { "absent" }),
        // The owned style is Copilot's alone, and it supports the prompt
        // hook (written, inert) like the other two, so this is always `Some`.
        prompt: Some(if had_prompt { "removed" } else { "absent" }),
        subagent_start: None,
        written: changed,
    })
}

// --- skills install / uninstall ----------------------------------------------

/// Reconcile one skills folder against [`managed_skills`]: install or update
/// every current skill, retire leftovers named by the receipt or by
/// [`RETIRED_SKILLS`] and return the per-skill report plus fresh receipt
/// records for everything now on disk.
///
/// `row_version` is the version the receipt row last recorded. Only Auto mode
/// reads it; every Install-mode caller passes `None`.
pub(crate) fn reconcile_skills(
    dir: &Path,
    prior: &[receipt::RecordedSkill],
    mode: ReconcileMode,
    row_version: Option<&str>,
) -> anyhow::Result<(SkillsReport, Vec<receipt::RecordedSkill>)> {
    reconcile_skill_set(
        dir,
        &managed_skill_set(),
        RETIRED_SKILLS,
        prior,
        mode,
        row_version,
    )
}

/// The engine behind [`reconcile_skills`], parameterized over the current
/// and retired skill sets so tests can exercise retirement while the real
/// retired list is still empty.
///
/// The receipt hash decides how a differing file is treated: a file whose
/// hash matches what an earlier install recorded is an old untouched copy
/// and is overwritten in place; anything else was edited by a person and is
/// preserved as `SKILL.md.bak` first. With no receipt every mismatch takes
/// the backup path, so losing the receipt never loses user content.
///
/// A skill missing on disk in Auto mode is read as removed by the person,
/// with one exception: a skill new in this release (its `since` is strictly
/// newer than `row_version`) that the row never recorded is installed as
/// `installed-new`, because the person never had the chance to decline it.
/// A covered row (any `covered:` or `covered-seed:` entry in `prior`) writes
/// no files and never gets one, and a missing or unparseable `row_version`
/// never reads as older.
fn reconcile_skill_set(
    dir: &Path,
    current: &[ManagedSkill],
    retired: &[&str],
    prior: &[receipt::RecordedSkill],
    mode: ReconcileMode,
    row_version: Option<&str>,
) -> anyhow::Result<(SkillsReport, Vec<receipt::RecordedSkill>)> {
    let prior_hash: std::collections::HashMap<&str, &str> = prior
        .iter()
        .map(|r| (r.name.as_str(), r.sha256.as_str()))
        .collect();
    let covered = prior.iter().any(|r| {
        r.name.starts_with(skills_placement::COVERED_PREFIX)
            || r.name.starts_with(skills_placement::SEED_PREFIX)
    });
    let mut skills = Vec::new();
    let mut records = Vec::new();

    for skill in current {
        let (name, content) = (skill.name, skill.content);
        let path = dir.join(name).join("SKILL.md");
        let status = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match mode {
                ReconcileMode::Install => {
                    config::save_bytes(&path, content.as_bytes())?;
                    records.push(record_of(name, content));
                    "installed"
                }
                ReconcileMode::Auto
                    if !covered
                        && !prior_hash.contains_key(name)
                        && row_version.is_some_and(|v| {
                            crystalline_service::instance::strictly_newer(skill.since, v)
                        }) =>
                {
                    config::save_bytes(&path, content.as_bytes())?;
                    records.push(record_of(name, content));
                    "installed-new"
                }
                ReconcileMode::Auto => "user-removed",
            },
            Err(e) => return Err(anyhow::anyhow!("could not read {}: {e}", path.display())),
            Ok(existing) if existing == content.as_bytes() => {
                records.push(record_of(name, content));
                "already-current"
            }
            Ok(existing) => {
                let file_hash = receipt::sha256_hex(&existing);
                let clean = prior_hash.get(name).copied() == Some(file_hash.as_str());
                if !clean {
                    config::save_bytes(&path.with_file_name("SKILL.md.bak"), &existing)?;
                }
                config::save_bytes(&path, content.as_bytes())?;
                records.push(record_of(name, content));
                if clean { "updated" } else { "updated-backup" }
            }
        };
        skills.push(SkillReport {
            name: name.to_string(),
            status,
        });
    }

    // Leftovers: names an earlier install recorded that the current set no
    // longer carries, then the static retired list for receipt-less
    // leftovers. `seen` keeps a name that appears in both from being retired
    // twice.
    let current_names: std::collections::HashSet<&str> = current.iter().map(|s| s.name).collect();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for r in prior {
        if current_names.contains(r.name.as_str()) || !seen.insert(r.name.as_str()) {
            continue;
        }
        // The receipt is attacker-writable local state; a hostile name is
        // skipped outright, silently, before it ever reaches `retire`'s
        // `dir.join(name)`. See `is_plain_skill_name`.
        if !is_plain_skill_name(&r.name) {
            continue;
        }
        if let Some(status) = retire(dir, &r.name, Some(&r.sha256))? {
            skills.push(SkillReport {
                name: r.name.clone(),
                status,
            });
        }
    }
    for &name in retired {
        if current_names.contains(name) || !seen.insert(name) {
            continue;
        }
        if let Some(status) = retire(dir, name, None)? {
            skills.push(SkillReport {
                name: name.to_string(),
                status,
            });
        }
    }

    Ok((
        SkillsReport {
            dir: dir.display().to_string(),
            skills,
            covered_by: None,
            over_mcp: false,
        },
        records,
    ))
}

/// Whether `name` is safe to use as a single path component under a skills
/// folder, i.e. whether `dir.join(name)` can only ever land inside `dir`.
///
/// [`managed_skills`] and [`RETIRED_SKILLS`] are compiled into this binary,
/// so their names are trusted outright. A name read back from the install
/// receipt is not: the receipt is attacker-writable local state (plain JSON
/// under `<state_dir>/installs.json`, editable by anything that can write
/// there), yet the leftover-retirement loops join a receipt name straight
/// onto the skills directory. `Path::join` treats an absolute second
/// argument as a full replacement of the first, so a recorded name of
/// `/etc/passwd` (or, on Windows, a drive-rooted path) would target that
/// path outright, and a name of `../../elsewhere` climbs out of the skills
/// folder through plain relative segments. Windows adds one more escape the
/// separator checks alone miss: a drive-relative name like `C:evil` carries
/// a prefix but no root and no separator at all, yet `Path::join` documents
/// that a path with a prefix replaces the base entirely, so `dir.join`
/// resolves it against drive C's current directory instead of `dir`.
/// A name is only usable once it is a single, plain path component:
/// non-empty, neither `.` nor `..`, and free of `/`, `\` and `:` (checked
/// on every platform, since a receipt written by one platform's binary can
/// end up read back on another). Rejecting `:` closes every Windows prefix
/// form - a drive prefix needs the colon, the UNC and verbatim forms all
/// need `\` - and costs nothing legitimate, since a colon is invalid in
/// Windows filenames anyway and no managed skill name carries one.
/// Anything else must be skipped outright wherever it would otherwise reach
/// the filesystem, never sanitized or truncated into something safe-looking.
pub(crate) fn is_plain_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
}

/// A fresh receipt record for a skill at its embedded content.
fn record_of(name: &str, content: &str) -> receipt::RecordedSkill {
    receipt::RecordedSkill {
        name: name.to_string(),
        sha256: receipt::sha256_hex(content.as_bytes()),
    }
}

/// Retire one leftover skill folder. A file matching its recorded hash is
/// provably ours and is deleted (folder pruned when emptied); anything else
/// present was edited or cannot be proven ours, so the live `SKILL.md` is
/// preserved as `SKILL.md.bak` instead - retired either way, destroyed
/// never. `None` when nothing was there to retire.
fn retire(
    dir: &Path,
    name: &str,
    recorded_sha256: Option<&str>,
) -> anyhow::Result<Option<&'static str>> {
    let skill_dir = dir.join(name);
    let path = skill_dir.join("SKILL.md");
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::anyhow!("could not read {}: {e}", path.display())),
        Ok(existing) => {
            let file_hash = receipt::sha256_hex(&existing);
            if recorded_sha256 == Some(file_hash.as_str()) {
                remove_skill(&path, &skill_dir)?;
                Ok(Some("removed-retired"))
            } else {
                let bak = skill_dir.join("SKILL.md.bak");
                // Windows refuses a rename onto an existing file; the old
                // backup loses to the newer divergence either way.
                let _ = std::fs::remove_file(&bak);
                std::fs::rename(&path, &bak)
                    .map_err(|e| anyhow::anyhow!("could not move {} aside: {e}", path.display()))?;
                Ok(Some("retired-backup"))
            }
        }
    }
}

/// Withdraw the built-in skill files from `dir` when the harness moves to
/// MCP delivery: every managed skill and every plain name in `prior`. A
/// `SKILL.md` equal to the embedded copy or to its recorded hash is removed
/// (`removed-mcp`, the folder pruned when that empties it); any other is a
/// person's edit and becomes `SKILL.md.bak` (`kept-bak`, replacing an older
/// backup, as [`retire`] does). A missing file is not reported.
pub(crate) fn withdraw_skills(
    dir: &Path,
    prior: &[receipt::RecordedSkill],
) -> anyhow::Result<SkillsReport> {
    let prior_hash: std::collections::HashMap<&str, &str> = prior
        .iter()
        .map(|r| (r.name.as_str(), r.sha256.as_str()))
        .collect();
    let managed = managed_skills();
    let embedded: std::collections::HashMap<&str, &str> = managed.iter().copied().collect();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut skills = Vec::new();
    // The managed set first, then the receipt's leftovers. The receipt is
    // attacker-writable local state, so a hostile name (and every
    // `covered:` marker) is skipped before it reaches `dir.join(name)`.
    let names = managed
        .iter()
        .map(|&(name, _)| name)
        .chain(prior.iter().map(|r| r.name.as_str()))
        .filter(|name| is_plain_skill_name(name));
    for name in names {
        if !seen.insert(name) {
            continue;
        }
        let skill_dir = dir.join(name);
        let path = skill_dir.join("SKILL.md");
        let existing = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(anyhow::anyhow!("could not read {}: {e}", path.display())),
            Ok(existing) => existing,
        };
        let clean = embedded.get(name).is_some_and(|c| existing == c.as_bytes())
            || prior_hash.get(name).copied() == Some(receipt::sha256_hex(&existing).as_str());
        let status = if clean {
            remove_skill(&path, &skill_dir)?;
            "removed-mcp"
        } else {
            let bak = skill_dir.join("SKILL.md.bak");
            // Windows refuses a rename onto an existing file; the old
            // backup loses to the newer edit, as in `retire`.
            let _ = std::fs::remove_file(&bak);
            std::fs::rename(&path, &bak)
                .map_err(|e| anyhow::anyhow!("could not move {} aside: {e}", path.display()))?;
            "kept-bak"
        };
        skills.push(SkillReport {
            name: name.to_string(),
            status,
        });
    }
    Ok(SkillsReport {
        dir: dir.display().to_string(),
        skills,
        covered_by: None,
        over_mcp: false,
    })
}

/// Remove each managed skill plus any receipt-recorded or list-retired
/// leftover. A file matching this binary's embedded copy or its own receipt
/// hash is untouched by the user and is dropped; a genuinely edited file is
/// kept (`kept-modified`) unless `force` is set. The receipt hash is what
/// keeps an old-but-clean skill from being mistaken for an edited one.
pub(crate) fn uninstall_skills(
    dir: &Path,
    prior: &[receipt::RecordedSkill],
    force: bool,
) -> anyhow::Result<SkillsReport> {
    let prior_hash: std::collections::HashMap<&str, &str> = prior
        .iter()
        .map(|r| (r.name.as_str(), r.sha256.as_str()))
        .collect();
    let mut skills = Vec::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();

    let drop_one = |name: &str, embedded: Option<&str>| -> anyhow::Result<Option<&'static str>> {
        let skill_dir = dir.join(name);
        let path = skill_dir.join("SKILL.md");
        match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(if embedded.is_some() {
                Some("absent")
            } else {
                None
            }),
            Err(e) => Err(anyhow::anyhow!("could not read {}: {e}", path.display())),
            Ok(existing) => {
                let file_hash = receipt::sha256_hex(&existing);
                let clean = embedded.is_some_and(|c| existing == c.as_bytes())
                    || prior_hash.get(name).copied() == Some(file_hash.as_str());
                if clean {
                    remove_skill(&path, &skill_dir)?;
                    Ok(Some("removed"))
                } else if force {
                    remove_skill(&path, &skill_dir)?;
                    Ok(Some("removed-forced"))
                } else {
                    Ok(Some("kept-modified"))
                }
            }
        }
    };

    for &(name, content) in managed_skills().iter() {
        seen.insert(name);
        if let Some(status) = drop_one(name, Some(content))? {
            skills.push(SkillReport {
                name: name.to_string(),
                status,
            });
        }
    }
    // Leftovers behind the current set: receipt names first (they carry a
    // hash), then the static retired list. Reported only when present.
    for r in prior {
        if !seen.insert(r.name.as_str()) {
            continue;
        }
        // The receipt is attacker-writable local state; a hostile name is
        // skipped outright, silently, before it ever reaches `drop_one`'s
        // `dir.join(name)`. See `is_plain_skill_name`.
        if !is_plain_skill_name(&r.name) {
            continue;
        }
        if let Some(status) = drop_one(&r.name, None)? {
            skills.push(SkillReport {
                name: r.name.clone(),
                status,
            });
        }
    }
    for &name in RETIRED_SKILLS {
        if !seen.insert(name) {
            continue;
        }
        if let Some(status) = drop_one(name, None)? {
            skills.push(SkillReport {
                name: name.to_string(),
                status,
            });
        }
    }

    Ok(SkillsReport {
        dir: dir.display().to_string(),
        skills,
        covered_by: None,
        over_mcp: false,
    })
}

/// Uninstall one row's skills from `dir`, honouring the reference count: at
/// user scope, a folder another receipt row still writes keeps every file
/// (`kept-shared`), and a covered row, which wrote nothing, removes nothing
/// (`covered`). Otherwise this is [`uninstall_skills`]. Project folders
/// belong to their row alone, so `user_scope = false` skips both checks.
/// `book` still holds the row being uninstalled; the count excludes it.
/// A project install run in the home folder aliases a user folder; that
/// layout is not supported, and its files are not counted.
#[allow(clippy::too_many_arguments)]
pub(crate) fn skills_to_remove(
    harness: HarnessKind,
    user_scope: bool,
    dir: &Path,
    prior: &[receipt::RecordedSkill],
    force: bool,
    book: &receipt::Receipt,
    folders: &skills_placement::Folders<'_>,
) -> anyhow::Result<SkillsReport> {
    let keep = if !user_scope {
        None
    } else if prior
        .iter()
        .any(|s| s.name.starts_with(skills_placement::COVERED_PREFIX))
    {
        Some("covered")
    } else if skills_placement::folder_written_by_others(dir, book, harness, folders) {
        Some("kept-shared")
    } else {
        None
    };
    match keep {
        None => uninstall_skills(dir, prior, force),
        // Only the skills this row recorded and that are on disk are named,
        // so a reader never gets a status for a file that is not there.
        Some(status) => Ok(SkillsReport {
            dir: dir.display().to_string(),
            skills: prior
                .iter()
                .filter(|r| is_plain_skill_name(&r.name))
                .filter(|r| dir.join(&r.name).join("SKILL.md").is_file())
                .map(|r| SkillReport {
                    name: r.name.clone(),
                    status,
                })
                .collect(),
            covered_by: None,
            over_mcp: false,
        }),
    }
}

/// Delete a skill's `SKILL.md`, then remove its folder when that leaves it
/// empty. The folder removal is best-effort and only ever runs on an empty
/// managed-skill folder, so nothing a person added alongside is disturbed.
fn remove_skill(path: &Path, skill_dir: &Path) -> anyhow::Result<()> {
    std::fs::remove_file(path)
        .map_err(|e| anyhow::anyhow!("could not remove {}: {e}", path.display()))?;
    if let Ok(mut entries) = std::fs::read_dir(skill_dir)
        && entries.next().is_none()
    {
        let _ = std::fs::remove_dir(skill_dir);
    }
    Ok(())
}

// --- reports -----------------------------------------------------------------

/// The MCP registration outcome. `manual_command` is present exactly when the
/// automatic path did not complete, and carries the command to run by hand.
///
/// A profile harness's entry lives in a JSON file, so its report also names
/// the file (`path`), a backup taken before the first change (`backup`) and
/// why the file could not be edited (`error`). The legacy harnesses register
/// through their CLI and leave all three out.
#[derive(Serialize)]
pub(crate) struct McpReport {
    pub(crate) status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) manual_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) backup: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

impl McpReport {
    pub(crate) fn new(status: &'static str, manual_command: Option<String>) -> McpReport {
        McpReport {
            status,
            manual_command,
            path: None,
            backup: None,
            error: None,
        }
    }
}

/// The hooks outcome: which file, what happened to each managed hook and
/// whether the file was rewritten at all. A profile harness installs the
/// session hook only, so its `stop` and `prompt` are `None` and left out of
/// the JSON; the legacy harnesses always carry both (spec decision 15).
#[derive(Serialize)]
pub(crate) struct HooksReport {
    /// The file the hooks live in, `None` for a harness without a session
    /// hook, whose `session_start` is `not-needed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    pub(crate) session_start: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stop: Option<&'static str>,
    /// What happened to the `UserPromptSubmit` hook, `None` for a harness
    /// [`prompt_hook_command`] answers `None` for (none of the legacy three:
    /// each gets an entry, Copilot's inert) and for the profile harnesses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) prompt: Option<&'static str>,
    /// What happened to the `SubagentStart` hook, with the same outcome
    /// words as `prompt`. `None` for every harness but Claude Code (see
    /// [`subagent_start_hook_applies`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) subagent_start: Option<&'static str>,
    pub(crate) written: bool,
}

/// The skills outcome: the target folder and the per-skill result. A
/// profile harness covered by another harness's folder writes nothing and
/// names that harness's id in `covered_by`.
#[derive(Serialize)]
pub(crate) struct SkillsReport {
    pub(crate) dir: String,
    pub(crate) skills: Vec<SkillReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) covered_by: Option<&'static str>,
    /// The harness gets its skills over MCP, so an install wrote no file.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) over_mcp: bool,
}

impl SkillsReport {
    /// Every skill's name and status.
    pub(crate) fn statuses(&self) -> impl Iterator<Item = (&str, &'static str)> {
        self.skills.iter().map(|s| (s.name.as_str(), s.status))
    }

    /// The skills an uninstall kept because a person edited them.
    pub(crate) fn kept_modified(&self) -> impl Iterator<Item = &str> {
        self.skills
            .iter()
            .filter(|s| s.status == "kept-modified")
            .map(|s| s.name.as_str())
    }
}

/// One skill's result within a [`SkillsReport`].
#[derive(Serialize)]
pub(crate) struct SkillReport {
    name: String,
    status: &'static str,
}

/// The receipt outcome: where it lives and whether this run rewrote it.
#[derive(Serialize)]
pub(crate) struct ReceiptReport {
    pub(crate) path: String,
    pub(crate) written: bool,
}

/// The always-on pointer outcome of a profile harness that has one: the
/// file and what happened to it.
#[derive(Serialize)]
pub(crate) struct PointerReport {
    pub(crate) path: String,
    pub(crate) status: &'static str,
}

/// The full result of an `install`. A skipped part is `None`, omitted from the
/// JSON entirely; `notices` carries harness-specific follow-up (Codex's trust
/// step, for one).
///
/// `pointer` and `backups` belong to the profile harnesses: the pointer file
/// a profile writes, and every backup this run took of a file it changed.
/// Both are left out when there is nothing to say, so a legacy report is
/// unchanged.
#[derive(Serialize)]
pub(crate) struct InstallReport {
    pub(crate) harness: &'static str,
    pub(crate) scope: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) mcp: Option<McpReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) hooks: Option<HooksReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pointer: Option<PointerReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) skills: Option<SkillsReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) receipt: Option<ReceiptReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) backups: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) notices: Vec<String>,
}

/// The full result of an `uninstall`. Same shape as [`InstallReport`]; every
/// part always runs, since `uninstall` has no skip options.
#[derive(Serialize)]
pub(crate) struct UninstallReport {
    pub(crate) harness: &'static str,
    pub(crate) scope: &'static str,
    pub(crate) mcp: McpReport,
    pub(crate) hooks: HooksReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pointer: Option<PointerReport>,
    pub(crate) skills: SkillsReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) receipt: Option<ReceiptReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) backups: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) notices: Vec<String>,
}

// --- human rendering ---------------------------------------------------------

/// The human-readable MCP line for a report status.
fn mcp_line(m: &McpReport) -> String {
    let manual = m.manual_command.as_deref().unwrap_or("");
    if m.path.is_some() {
        return mcp_file_line(m, manual);
    }
    match m.status {
        "already-present" => "already registered".to_string(),
        "already-present-customised" => format!(
            "already registered, and left as it is because it is not the entry this install writes. To register Crystalline's own, run: {manual}"
        ),
        "repaired" => "re-registered (it predated the --harness argument)".to_string(),
        "repair-failed" => format!(
            "the old registration was removed and the new one could not be added, so there is no registration right now. Add it with: {manual}"
        ),
        "registered" => "registered".to_string(),
        "removed" => "removed".to_string(),
        "not-present" => "not registered (nothing to remove)".to_string(),
        "cli-missing" => {
            format!("harness CLI not found. Register it yourself with: {manual}")
        }
        "failed" => format!("registration failed. Register it yourself with: {manual}"),
        other => other.to_string(),
    }
}

/// The human-readable MCP line for a profile harness, whose entry lives in
/// the file the report names on the next line.
fn mcp_file_line(m: &McpReport, manual: &str) -> String {
    let error = m.error.as_deref().unwrap_or("");
    match m.status {
        "registered" => "registered".to_string(),
        "repaired" => "updated to the entry this install writes".to_string(),
        "already-present" => "already registered".to_string(),
        "already-present-customised" => format!(
            "already registered, and left as it is because it is not the entry this install writes. {manual}"
        ),
        "removed" => "removed".to_string(),
        "removed-forced" => "removed (it was not the entry this install writes)".to_string(),
        "kept-customised" => "kept, because it is not the entry this install writes. Run the uninstall with --force to remove it".to_string(),
        "not-present" => "not registered (nothing to remove)".to_string(),
        "failed" if manual.is_empty() => format!("the file could not be edited and is unchanged: {error}"),
        "failed" => format!("the file could not be edited and is unchanged: {error}. {manual}"),
        other => other.to_string(),
    }
}

/// The human-readable label for a per-hook status.
fn hook_label(status: &str) -> &str {
    match status {
        "already-present" => "already present",
        "absent" => "not present",
        "not-needed" => "not needed",
        other => other,
    }
}

/// The human-readable label for a per-skill status.
fn skill_label(status: &str) -> &str {
    match status {
        "already-current" => "already current",
        "kept-modified" => "kept (locally modified)",
        "removed-forced" => "removed (was locally modified)",
        "updated-backup" => "updated (your edited copy kept as SKILL.md.bak)",
        "removed-retired" => "removed (retired in this version)",
        "retired-backup" => "retired (your copy kept as SKILL.md.bak)",
        "user-removed" => "not reinstalled (removed by you)",
        "installed-new" => "installed (new in this version)",
        "kept-shared" => "kept (another harness still uses this folder)",
        "covered" => "nothing to remove (another harness's folder covered it)",
        "removed-mcp" => "removed (delivered over MCP now)",
        "kept-bak" => "kept as SKILL.md.bak (locally modified)",
        other => other,
    }
}

/// The parts of a report [`render_human`] prints.
struct Parts<'a> {
    mcp: Option<&'a McpReport>,
    hooks: Option<&'a HooksReport>,
    pointer: Option<&'a PointerReport>,
    skills: Option<&'a SkillsReport>,
    receipt: Option<&'a ReceiptReport>,
    backups: &'a [String],
    notices: &'a [String],
}

/// Render the shared body of an install or uninstall report under a header
/// line. Skipped parts render as `skipped`; notices trail after a blank line.
/// Only the parts a report has are printed: a profile harness has no Stop
/// or UserPromptSubmit hook, and only a profile harness names its MCP file,
/// a pointer file and backups.
fn render_human(header: String, parts: Parts<'_>) -> String {
    let mut out = header;
    out.push('\n');
    match parts.mcp {
        None => out.push_str("  MCP server: skipped\n"),
        Some(m) => {
            out.push_str(&format!("  MCP server: {}\n", mcp_line(m)));
            if let Some(path) = &m.path {
                out.push_str(&format!("  MCP file: {path}\n"));
            }
        }
    }
    match parts.hooks {
        None => out.push_str("  Hooks: skipped\n"),
        Some(h) => {
            out.push_str(&format!(
                "  SessionStart hook: {}\n",
                hook_label(h.session_start)
            ));
            if let Some(stop) = h.stop {
                out.push_str(&format!("  Stop hook: {}\n", hook_label(stop)));
            }
            if let Some(prompt) = h.prompt {
                out.push_str(&format!(
                    "  UserPromptSubmit hook: {}\n",
                    hook_label(prompt)
                ));
            }
            if let Some(subagent_start) = h.subagent_start {
                out.push_str(&format!(
                    "  SubagentStart hook: {}\n",
                    hook_label(subagent_start)
                ));
            }
            if let Some(path) = &h.path {
                out.push_str(&format!("  Settings file: {path}\n"));
            }
        }
    }
    if let Some(p) = parts.pointer {
        out.push_str(&format!(
            "  Pointer file: {} ({})\n",
            p.path,
            pointer_label(p.status)
        ));
    }
    match parts.skills {
        None => out.push_str("  Skills: skipped\n"),
        Some(s) if s.over_mcp => out.push_str("  Skills: delivered over MCP\n"),
        Some(s) => {
            match s.covered_by.and_then(HarnessKind::from_id) {
                Some(by) => out.push_str(&format!(
                    "  Skills: covered by {}, which the {} install writes\n",
                    s.dir,
                    by.display_name()
                )),
                None => out.push_str(&format!("  Skills folder: {}\n", s.dir)),
            }
            for sk in &s.skills {
                out.push_str(&format!("    {}: {}\n", sk.name, skill_label(sk.status)));
            }
        }
    }
    if let Some(r) = parts.receipt {
        let state = if r.written { "" } else { " (not written)" };
        out.push_str(&format!("  Install receipt: {}{state}\n", r.path));
    }
    for backup in parts.backups {
        out.push_str(&format!(
            "  Backup of the file before this change: {backup}\n"
        ));
    }
    for note in parts.notices {
        out.push('\n');
        out.push_str(note);
        out.push('\n');
    }
    out
}

/// The human-readable label for a pointer file status.
fn pointer_label(status: &str) -> &str {
    match status {
        "already-present" => "already present",
        "kept-modified" => "kept, because it has no Crystalline marker",
        "removed-forced" => "removed (it had no Crystalline marker)",
        "absent" => "not present",
        other => other,
    }
}

// --- entry points ------------------------------------------------------------

/// Run `crystalline install`: register the MCP server, install the hooks and
/// copy the skills for one harness, each part skippable. Never returns an
/// error for a missing or failing harness CLI (that degrades to a printed
/// manual command); a genuinely unreadable or unparseable settings file, or a
/// filesystem error writing a skill, does surface as an error.
///
/// After a successful install, [`ask_update_check`] asks once per machine
/// whether to check daily for a newer Crystalline.
pub fn run_install(opts: InstallOptions, json: bool) -> anyhow::Result<()> {
    if opts.harness.profile().is_legacy() {
        install_legacy(opts, json)?;
    } else {
        install_profile::run_install(&opts, json)?;
    }
    ask_update_check(json);
    Ok(())
}

/// [`run_install`] for the legacy harnesses (Claude Code, Codex, Copilot).
fn install_legacy(opts: InstallOptions, json: bool) -> anyhow::Result<()> {
    let paths = harness_paths(opts.harness, opts.project);
    let scope = if opts.project { "project" } else { "user" };

    // Receipt context first: the prior record's hashes feed the skills
    // reconcile, so it must be in hand before any part runs. A corrupt
    // receipt is disposable state and is regenerated from empty.
    let receipt_path = receipt::receipt_path().ok();
    let mut book = receipt_path
        .as_deref()
        .map(|p| receipt::load(p).unwrap_or_default())
        .unwrap_or_default();
    let project_path = if opts.project {
        let cwd = std::env::current_dir()
            .map_err(|e| anyhow::anyhow!("could not resolve the working directory: {e}"))?;
        Some(cwd.canonicalize().unwrap_or(cwd).display().to_string())
    } else {
        None
    };
    let prior = book
        .find(opts.harness.id(), scope, project_path.as_deref())
        .cloned();

    let mcp = if opts.skip_mcp {
        None
    } else {
        Some(install_mcp(opts.harness, opts.project))
    };
    let hooks = if opts.skip_hooks {
        None
    } else {
        Some(install_hooks(opts.harness, &paths.settings)?)
    };
    let mut new_records = None;
    let over_mcp = !opts.project && prior.as_ref().is_some_and(gets_skills_over_mcp);
    let skills = if opts.skip_skills {
        None
    } else if over_mcp {
        // The session hook withdrew the files; writing them back would show
        // every skill twice. The row keeps what it recorded.
        new_records = prior.as_ref().map(|p| p.skills.clone());
        Some(skills_over_mcp_report(&paths.skills_dir))
    } else {
        let prior_skills = prior.as_ref().map(|p| p.skills.as_slice()).unwrap_or(&[]);
        let (report, records) = reconcile_skills(
            &paths.skills_dir,
            prior_skills,
            ReconcileMode::Install,
            None,
        )?;
        new_records = Some(records);
        Some(report)
    };

    let mut notices = Vec::new();
    if !opts.skip_hooks
        && let Some(notice) = path_binary_notice()
    {
        notices.push(notice);
    }
    // A fresh install with nothing registered yet leaves an agent with
    // nowhere to capture what it learns; point at both ways to fix that
    // (the CLI now that install is done, or the MCP tool itself at runtime).
    // A config load failure here is not install's problem to report twice
    // over - it is silently skipped rather than turning an otherwise
    // successful install into a failure.
    if let Ok(loaded) = crystalline_service::overlay::load(None)
        && loaded.effective.domains.is_empty()
    {
        notices.push(
            "No domains registered yet. Create one with: crystalline domain add <name> <path> - or let an agent create one at runtime with the add_domain tool."
                .to_string(),
        );
    }
    if opts.harness == HarnessKind::Codex {
        if !opts.skip_mcp && opts.project {
            notices.push(
                "Codex registers MCP servers for your user, so the crystalline server was added globally even with --project."
                    .to_string(),
            );
        }
        if !opts.skip_hooks {
            notices.push(
                "Codex loads hooks only after you trust them. Run /hooks inside Codex to review and trust the crystalline hooks."
                    .to_string(),
            );
            if opts.project {
                notices.push(
                    "The project hooks in .codex/hooks.json need trusting in this repository specifically."
                        .to_string(),
                );
            }
        }
    }
    if opts.harness == HarnessKind::Copilot && opts.project {
        if !opts.skip_mcp {
            notices.push(
                "GitHub Copilot registers MCP servers for your user, so the crystalline server was added globally even with --project."
                    .to_string(),
            );
        }
        if !opts.skip_hooks || !opts.skip_skills {
            notices.push(
                "Copilot loads repository hooks and skills only in a trusted folder. Confirm the trust prompt for this repository so the .github hooks and skills can load."
                    .to_string(),
            );
        }
    }

    // The receipt records the union of everything ever installed here: a
    // part skipped on this run keeps its earlier record, since skipping
    // means "do not touch", not "undo".
    let prior_parts = prior.as_ref().map(|p| p.parts).unwrap_or_default();
    let merged_parts = receipt::Parts {
        mcp: prior_parts.mcp || !opts.skip_mcp,
        hooks: prior_parts.hooks || !opts.skip_hooks,
        skills: prior_parts.skills || !opts.skip_skills,
    };

    // The version stamped here is what the session-start auto-reconcile
    // compares against: a match means "nothing to do". Stamping the current
    // binary's version unconditionally would disarm that check for a part
    // this run skipped but `merged_parts` still carries as true - hooks or
    // skills installed by an earlier run and left untouched here, not
    // reinstalled fresh. mcp is excluded from this decision on purpose: it
    // is version-independent and the auto-reconcile never replays it, so a
    // skipped MCP registration has nothing that could go stale. Only when
    // this run actually skipped a hooks or skills part that is recorded true
    // do we carry the prior entry's version forward instead, so a later
    // session start still sees the mismatch and reconciles the part this run
    // left alone.
    let skipped_a_recorded_part =
        (opts.skip_hooks && merged_parts.hooks) || (opts.skip_skills && merged_parts.skills);
    let version = if skipped_a_recorded_part {
        prior
            .as_ref()
            .map(|p| p.version.clone())
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
    } else {
        env!("CARGO_PKG_VERSION").to_string()
    };

    let mut row = receipt::InstallRecord {
        harness: opts.harness.id().to_string(),
        scope: scope.to_string(),
        project_path,
        version,
        parts: merged_parts,
        skills: match new_records {
            Some(records) => records,
            None => prior.as_ref().map(|p| p.skills.clone()).unwrap_or_default(),
        },
        ..Default::default()
    };
    carry_delivery(&mut row, prior.as_ref());
    book.upsert(row);
    // A harness that reads another row's folder may now be covered by this
    // install, or a covered one handed back its own folder. Nothing to do,
    // and no file touched, on a machine with only the legacy harnesses.
    let roots = crystalline_core::HarnessRoots::of_user();
    let (_, rebalance_notices) = skills_placement::rebalance(
        &mut book,
        &skills_placement::Folders { roots: &roots },
        None,
    );
    notices.extend(rebalance_notices);
    let receipt_report = match &receipt_path {
        Some(path) => match receipt::save(path, &book) {
            Ok(()) => Some(ReceiptReport {
                path: path.display().to_string(),
                written: true,
            }),
            Err(e) => {
                notices.push(format!(
                    "Could not write the install receipt ({e}). Session-start auto-updates will not cover this install until a later `crystalline install` succeeds."
                ));
                Some(ReceiptReport {
                    path: path.display().to_string(),
                    written: false,
                })
            }
        },
        None => {
            notices.push(
                "Could not resolve the state directory for the install receipt; session-start auto-updates will not cover this install."
                    .to_string(),
            );
            None
        }
    };

    let report = InstallReport {
        harness: opts.harness.id(),
        scope,
        mcp,
        hooks,
        pointer: None,
        skills,
        receipt: receipt_report,
        backups: Vec::new(),
        notices,
    };
    print_install(&report, opts.harness, json)
}

/// Print an install report: one JSON line, or the human summary.
pub(crate) fn print_install(
    report: &InstallReport,
    harness: HarnessKind,
    json: bool,
) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string(report)?);
    } else {
        let header = format!(
            "Installed Crystalline for {} ({} scope).",
            harness.display_name(),
            report.scope
        );
        print!(
            "{}",
            render_human(
                header,
                Parts {
                    mcp: report.mcp.as_ref(),
                    hooks: report.hooks.as_ref(),
                    pointer: report.pointer.as_ref(),
                    skills: report.skills.as_ref(),
                    receipt: report.receipt.as_ref(),
                    backups: &report.backups,
                    notices: &report.notices,
                },
            )
        );
    }
    Ok(())
}

/// Run `crystalline uninstall`: deregister the MCP server, remove the managed
/// hooks and drop the managed skills for one harness, leaving every foreign
/// hook, key and skill untouched. A locally edited skill is kept unless
/// `force` is set.
pub fn run_uninstall(
    harness: HarnessKind,
    project: bool,
    force: bool,
    json: bool,
) -> anyhow::Result<()> {
    if !harness.profile().is_legacy() {
        return install_profile::run_uninstall(harness, project, force, json);
    }
    let paths = harness_paths(harness, project);
    let scope = if project { "project" } else { "user" };

    // Receipt context first, mirroring run_install: the prior record's skill
    // hashes are what let uninstall recognize an old-but-clean skill that
    // predates this binary's embedded copy.
    let receipt_path = receipt::receipt_path().ok();
    let mut book = receipt_path
        .as_deref()
        .map(|p| receipt::load(p).unwrap_or_default())
        .unwrap_or_default();
    let project_path = if project {
        let cwd = std::env::current_dir()
            .map_err(|e| anyhow::anyhow!("could not resolve the working directory: {e}"))?;
        Some(cwd.canonicalize().unwrap_or(cwd).display().to_string())
    } else {
        None
    };
    let prior = book
        .find(harness.id(), scope, project_path.as_deref())
        .cloned();

    // The scope this run was asked for is the scope the receipt lookup above
    // matched on, so `prior.scope` and this flag are the same statement; the
    // flag is the one that survives a machine with no receipt at all.
    let mcp = uninstall_mcp(harness, project);
    let hooks = uninstall_hooks(harness, &paths.settings)?;
    let prior_skills = prior.as_ref().map(|p| p.skills.as_slice()).unwrap_or(&[]);
    let roots = crystalline_core::HarnessRoots::of_user();
    let folders = skills_placement::Folders { roots: &roots };
    let skills = skills_to_remove(
        harness,
        !project,
        &paths.skills_dir,
        prior_skills,
        force,
        &book,
        &folders,
    )?;

    let mut notices = Vec::new();
    if harness == HarnessKind::Codex {
        notices.push(
            "If you trusted the crystalline hooks in Codex, revisit /hooks now that they are gone."
                .to_string(),
        );
    }

    // Prune this target's entry from the receipt, saving only when something
    // was actually there to remove: an uninstall of a target the receipt
    // never knew about must never touch the file.
    let removed = book.remove(harness.id(), scope, project_path.as_deref());
    // With this row gone, a harness it covered writes its own folder again
    // (the hand-over). A no-op, touching no file, on a legacy-only machine.
    // The removed row's list seeds that hand-over, so a skill the person
    // removed under the cover stays removed.
    let (rebalanced, rebalance_notices) =
        skills_placement::rebalance(&mut book, &folders, prior.as_ref());
    notices.extend(rebalance_notices);
    let receipt_report = if removed || rebalanced {
        match &receipt_path {
            Some(path) => match receipt::save(path, &book) {
                Ok(()) => Some(ReceiptReport {
                    path: path.display().to_string(),
                    written: true,
                }),
                Err(e) => {
                    notices.push(format!(
                        "Could not update the install receipt ({e}). It may still list this install as present."
                    ));
                    Some(ReceiptReport {
                        path: path.display().to_string(),
                        written: false,
                    })
                }
            },
            None => {
                notices.push(
                    "Could not resolve the state directory for the install receipt; it may still list this install as present."
                        .to_string(),
                );
                None
            }
        }
    } else {
        None
    };

    let report = UninstallReport {
        harness: harness.id(),
        scope,
        mcp,
        hooks,
        pointer: None,
        skills,
        receipt: receipt_report,
        backups: Vec::new(),
        notices,
    };
    print_uninstall(&report, harness, json)
}

/// Print an uninstall report: one JSON line, or the human summary.
pub(crate) fn print_uninstall(
    report: &UninstallReport,
    harness: HarnessKind,
    json: bool,
) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string(report)?);
    } else {
        let header = format!(
            "Removed Crystalline from {} ({} scope).",
            harness.display_name(),
            report.scope
        );
        print!(
            "{}",
            render_human(
                header,
                Parts {
                    mcp: Some(&report.mcp),
                    hooks: Some(&report.hooks),
                    pointer: report.pointer.as_ref(),
                    skills: Some(&report.skills),
                    receipt: report.receipt.as_ref(),
                    backups: &report.backups,
                    notices: &report.notices,
                },
            )
        );
    }
    Ok(())
}

// --- session-start auto-reconcile ---------------------------------------------

/// The session-start auto-update: called by `crystalline prompt system`
/// before it emits the routing prompt, and by [`refresh_at_mcp_start`] for a
/// harness without a session hook. Every receipt entry that applies here
/// (all user-scope installs, plus project-scope installs recorded for
/// exactly this working directory) and was last reconciled by a different
/// binary version gets its hooks and skills parts re-run with the options
/// that install recorded. Never the MCP part: registration is
/// version-independent and shelling out to a harness CLI from inside a
/// running hook is slow and fragile.
///
/// Fast by requirement: the no-op path (matching versions, or no receipt at
/// all) costs one small-file read and string compares - no hashing, no
/// skill IO and no cwd canonicalize unless a version-mismatched
/// project-scope entry exists.
///
/// Best-effort by design: this runs inside a SessionStart hook, so nothing
/// here may ever break the routing prompt. Every outcome, success or
/// failure, is at most a one-line notice in the returned list.
pub(crate) fn auto_reconcile(current_version: &str, cwd: &Path) -> Vec<String> {
    let Ok(path) = receipt::receipt_path() else {
        return Vec::new();
    };
    // Under the receipt lock, so a bridge's `skills/list` record or another
    // session's start written meanwhile is not lost. A busy lock skips the
    // refresh for this session; the next one catches up.
    let mut notices = Vec::new();
    let mut ran = false;
    let saved = receipt::update(&path, |book| {
        ran = true;
        refresh_entries(book, current_version, cwd, &mut notices)
    });
    if ran && saved.is_err() {
        notices.push(
            "[crystalline] Could not rewrite the install receipt; the refresh may re-run next session."
                .to_string(),
        );
    }
    notices
}

/// Run [`auto_reconcile`] once at the start of `crystalline mcp --harness
/// <id>` when that harness has no session hook that would do it (OpenCode).
/// Every other harness, an unknown id and a registration without the flag
/// do nothing here.
///
/// The notices go to stderr, since stdout belongs to MCP, and a stderr
/// nobody reads is no error. A failed refresh of one install is one of those
/// notices. A receipt that does not load and a lock that cannot be taken are
/// passed over in silence, and a busy lock costs at most its 200 ms. The
/// server starts either way.
pub(crate) fn refresh_at_mcp_start(harness: Option<&str>) {
    if !harness.is_some_and(install_profile::has_no_session_hook) {
        return;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut stderr = std::io::stderr();
    for notice in auto_reconcile(env!("CARGO_PKG_VERSION"), &cwd) {
        let _ = writeln!(stderr, "{notice}");
    }
}

/// The body of [`auto_reconcile`] on a loaded book: refresh the entries
/// that apply here and rebalance the shared skills folders. Returns whether
/// the book changed and must be saved.
fn refresh_entries(
    book: &mut receipt::Receipt,
    current_version: &str,
    cwd: &Path,
    notices: &mut Vec<String>,
) -> bool {
    // Resolved lazily: the canonicalize syscall only happens once a
    // version-mismatched project entry actually needs matching.
    let mut cwd_key: Option<String> = None;
    let mut changed = false;
    for entry in &mut book.installs {
        if entry.version == current_version {
            continue;
        }
        let applies = match entry.scope.as_str() {
            "user" => true,
            "project" => {
                let key = cwd_key.get_or_insert_with(|| {
                    cwd.canonicalize()
                        .unwrap_or_else(|_| cwd.to_path_buf())
                        .display()
                        .to_string()
                });
                entry.project_path.as_deref() == Some(key.as_str())
            }
            _ => false,
        };
        if !applies {
            continue;
        }
        let Some(harness) = HarnessKind::from_id(&entry.harness) else {
            continue;
        };
        let paths = harness_paths(harness, entry.scope == "project");
        match reconcile_entry(harness, entry, &paths) {
            Ok(()) => {
                notices.push(format!(
                    "[crystalline] Refreshed the {} install ({} -> {current_version}); updated skills load fresh next session.",
                    entry.harness, entry.version
                ));
                entry.version = current_version.to_string();
                changed = true;
            }
            Err(e) => notices.push(format!(
                "[crystalline] Refreshing the {} install to {current_version} failed: {e}. Run `crystalline install {}` by hand.",
                entry.harness, entry.harness
            )),
        }
    }
    // The rebalance runs even when no version differs, so a hand-over an
    // older binary missed heals here. It only looks at rows and paths, so the
    // no-op path stays the one receipt read above.
    let roots = crystalline_core::HarnessRoots::of_user();
    let (rebalanced, rebalance_notices) =
        skills_placement::rebalance(book, &skills_placement::Folders { roots: &roots }, None);
    notices.extend(
        rebalance_notices
            .into_iter()
            .map(|n| format!("[crystalline] {n}")),
    );
    changed | rebalanced
}

/// Whether a receipt row gets its skills over MCP, so no skill file is
/// written for it. Only the session hook records this, on a user-scope row.
pub(crate) fn gets_skills_over_mcp(row: &receipt::InstallRecord) -> bool {
    row.skills_delivery == Some(crystalline_core::SkillDelivery::Mcp)
}

/// The report of a skills part that wrote nothing because the harness gets
/// its skills over MCP.
pub(crate) fn skills_over_mcp_report(dir: &Path) -> SkillsReport {
    SkillsReport {
        dir: dir.display().to_string(),
        skills: Vec::new(),
        covered_by: None,
        over_mcp: true,
    }
}

/// A new user-scope row carries the five delivery fields of the row it
/// replaces: only the session hook decides the delivery, an install never
/// does. A project-scope row has none.
pub(crate) fn carry_delivery(
    row: &mut receipt::InstallRecord,
    prior: Option<&receipt::InstallRecord>,
) {
    let Some(prior) = prior.filter(|p| p.scope == "user" && row.scope == "user") else {
        return;
    };
    row.skills_delivery = prior.skills_delivery;
    row.skills_delivery_why = prior.skills_delivery_why.clone();
    row.skills_list_seen_at = prior.skills_list_seen_at;
    row.sessions_since_seen = prior.sessions_since_seen;
    row.last_session_start = prior.last_session_start;
}

/// Re-run one receipt entry's hooks and skills parts. Project-scope paths
/// from `harness_paths` are relative to the working directory, which is
/// exactly the recorded project directory whenever this is called.
fn reconcile_entry(
    harness: HarnessKind,
    entry: &mut receipt::InstallRecord,
    paths: &HarnessPaths,
) -> anyhow::Result<()> {
    // A profile harness keeps a stored absolute program, may have a pointer
    // file and writes the skills folder its profile names.
    if !harness.profile().is_legacy() {
        return install_profile::reconcile(harness, entry);
    }
    if entry.parts.hooks {
        install_hooks(harness, &paths.settings)?;
    }
    // A covered row wrote no files: Auto mode on its marker alone would see
    // every skill missing and record an empty list, losing the marker the
    // hand-over depends on. A row on MCP has no files at all.
    if entry.parts.skills && !skills_placement::is_covered(entry) && !gets_skills_over_mcp(entry) {
        let (_, records) = reconcile_skills(
            &paths.skills_dir,
            &entry.skills,
            ReconcileMode::Auto,
            Some(entry.version.as_str()),
        )?;
        entry.skills = records;
    }
    Ok(())
}

// --- the install-time update question (S25-S27) ---------------------------

/// The question `crystalline install` asks once per machine, on stderr.
pub(crate) const UPDATE_QUESTION: &str =
    "Check once a day for a newer Crystalline? Nothing is installed without you. [y/N] ";

/// What a no prints, and the one stderr line a non-interactive install
/// prints, once per machine, where it would have asked. Information for
/// the person, not an instruction.
pub(crate) const UPDATE_STAYS_OFF: &str =
    "Daily update check: off (`crystalline update auto on` turns it on).";

/// What [`should_ask`] decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ask {
    /// Ask at the terminal.
    Question,
    /// Not a terminal: print [`UPDATE_STAYS_OFF`] on stderr once per
    /// machine (the receipt's `update_check_hinted`); the question's stamp
    /// stays unset, so a later interactive install still asks.
    Hint,
    /// Say nothing and record nothing.
    Silent,
}

/// What [`ask_update_check`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AskOutcome {
    /// Asked; `true` for a yes.
    Asked(bool),
    /// Printed [`UPDATE_STAYS_OFF`] instead of asking.
    Hint,
    /// Nothing said.
    Silent,
}

/// Whether the install asks (S25, S26): never with `--json`, when anyone
/// set `update.check` (the config or `CRYSTALLINE_UPDATE_CHECK`), when this
/// machine was asked before, or when an update may not be offered for this
/// binary (`suppressed`: `CI`, `NO_UPDATE_NOTIFIER`, Docker, mcpb, an app
/// package, an unofficial build). Otherwise it asks when stdin and stderr
/// are terminals (`tty`) and prints the hint when they are not. Pure.
pub(crate) fn should_ask(
    tty: bool,
    json: bool,
    config_set: bool,
    env_set: bool,
    asked: bool,
    suppressed: bool,
) -> Ask {
    if json || config_set || env_set || asked || suppressed {
        Ask::Silent
    } else if tty {
        Ask::Question
    } else {
        Ask::Hint
    }
}

/// Everything [`ask_with`] reads, writes and asks through, so the flow runs
/// in tests without a terminal, a daemon or this machine's receipt.
pub(crate) struct AskSeams<'a> {
    /// stdin and stderr are terminals ([`interactive`]).
    pub(crate) tty: bool,
    pub(crate) json: bool,
    /// `CRYSTALLINE_UPDATE_CHECK` is set ([`env_decided`]).
    pub(crate) env_set: bool,
    /// See [`should_ask`].
    pub(crate) suppressed: bool,
    /// The receipt that holds the stamp.
    pub(crate) receipt: &'a Path,
    pub(crate) now: Stamp,
    /// Whether the stored config sets `update.check`; `None` when it does
    /// not load. Read last, since it may open the database.
    pub(crate) config_set: &'a mut dyn FnMut() -> Option<bool>,
    /// Asks the question; `true` for a yes.
    pub(crate) answer: &'a mut dyn FnMut() -> bool,
    /// Turns the check on the way `update auto on` does and answers the
    /// lines to print.
    pub(crate) turn_on: &'a mut dyn FnMut() -> anyhow::Result<Vec<String>>,
    /// Where the lines go (stderr outside tests).
    pub(crate) err: &'a mut dyn Write,
}

/// The install-time question over `seams`: the cheap checks first and the
/// config last, then [`should_ask`]. Before it asks, the stamp is written,
/// so an interrupt counts as a no; a receipt that cannot be read or a config
/// that does not load is silence, never a question asked again and again.
pub(crate) fn ask_with(seams: AskSeams<'_>) -> AskOutcome {
    if seams.json || seams.suppressed {
        return AskOutcome::Silent;
    }
    let Ok(mut book) = receipt::load(seams.receipt) else {
        return AskOutcome::Silent;
    };
    let asked = book.update_check_asked.is_some();
    if asked || seams.env_set {
        return AskOutcome::Silent;
    }
    let Some(config_set) = (seams.config_set)() else {
        return AskOutcome::Silent;
    };
    match should_ask(
        seams.tty,
        seams.json,
        config_set,
        seams.env_set,
        asked,
        seams.suppressed,
    ) {
        Ask::Silent => AskOutcome::Silent,
        Ask::Hint => {
            if book.update_check_hinted.is_some() {
                return AskOutcome::Silent;
            }
            book.update_check_hinted = Some(seams.now);
            if receipt::save(seams.receipt, &book).is_err() {
                // Unrecorded, it would be printed at every install.
                return AskOutcome::Silent;
            }
            let _ = writeln!(seams.err, "{UPDATE_STAYS_OFF}");
            AskOutcome::Hint
        }
        Ask::Question => {
            book.update_check_asked = Some(seams.now);
            if receipt::save(seams.receipt, &book).is_err() {
                // Unrecorded, it would be asked at every install.
                return AskOutcome::Silent;
            }
            let yes = (seams.answer)();
            if yes {
                match (seams.turn_on)() {
                    Ok(lines) => {
                        for line in lines {
                            let _ = writeln!(seams.err, "{line}");
                        }
                    }
                    Err(e) => {
                        let _ = writeln!(
                            seams.err,
                            "Could not turn the update check on ({e:#}). Turn it on with: crystalline update auto on"
                        );
                    }
                }
            } else {
                let _ = writeln!(seams.err, "{UPDATE_STAYS_OFF}");
            }
            AskOutcome::Asked(yes)
        }
    }
}

/// Ask once per machine, after a successful install, whether to check daily
/// for a newer Crystalline (S25-S27). Never called by [`auto_reconcile`].
/// The question, the answer's line and the hint go to stderr; `--json`
/// output is untouched. Every failure is silence: the install already
/// succeeded.
pub(crate) fn ask_update_check(json: bool) -> AskOutcome {
    if json {
        return AskOutcome::Silent;
    }
    let env = |name: &str| std::env::var(name).ok();
    let detection = crystalline_service::update::detect_here().detection;
    let Ok(receipt_path) = receipt::receipt_path() else {
        return AskOutcome::Silent;
    };
    // The install summary on stdout comes before the question.
    let _ = std::io::stdout().flush();
    ask_with(AskSeams {
        tty: interactive(
            std::io::stdin().is_terminal(),
            std::io::stderr().is_terminal(),
        ),
        json,
        env_set: env_decided(std::env::var_os(UPDATE_CHECK_ENV)),
        suppressed: !update::may_offer(&env, &detection),
        receipt: &receipt_path,
        now: time::now(),
        config_set: &mut config_sets_update_check,
        answer: &mut || update::ask_at_terminal(UPDATE_QUESTION),
        turn_on: &mut || {
            let data = crate::on_runtime_value_current_thread(|| update::set_update_check(true))??;
            Ok(update::auto_lines(&data, &detection, Path::new("/"), true))
        },
        err: &mut std::io::stderr(),
    })
}

/// The variable that sets `update.check` from the environment.
const UPDATE_CHECK_ENV: &str = "CRYSTALLINE_UPDATE_CHECK";

/// Whether the question can be asked: the answer comes from stdin and the
/// question goes to stderr, so both must be terminals (an install run with
/// `2>log` must not wait on a question nobody sees). Pure.
pub(crate) fn interactive(stdin_tty: bool, stderr_tty: bool) -> bool {
    stdin_tty && stderr_tty
}

/// Whether `CRYSTALLINE_UPDATE_CHECK` decides the setting: set to anything
/// but an empty value, which the settings overlay reads as unset. Pure.
pub(crate) fn env_decided(value: Option<std::ffi::OsString>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

/// Whether the stored configuration sets `update.check`, true or false:
/// config.yaml, or the configuration document on Postgres together with the
/// config.yaml under it. `None` when it does not load.
fn config_sets_update_check() -> Option<bool> {
    let loaded =
        crate::on_runtime_value_current_thread(|| crystalline_service::config_for_report(None))
            .ok()?
            .ok()?;
    let sets =
        |config: &config::GlobalConfig| config.update.as_ref().and_then(|u| u.check).is_some();
    Some(sets(&loaded.file) || loaded.base.as_ref().is_some_and(sets))
}

#[cfg(test)]
mod update_question_tests {
    use super::*;
    use crystalline_core::update::{Detection, InstallMethod, Refusal};

    fn at() -> Stamp {
        Stamp::from_ymd_hms(2026, 11, 18, 9, 0, 0).unwrap()
    }

    /// What one run of [`ask_with`] did besides its outcome.
    struct Run {
        outcome: AskOutcome,
        err: String,
        asked: usize,
        turned_on: usize,
        config_read: usize,
    }

    /// The inputs of one run: see [`AskSeams`]; `yes` is the answer.
    struct Case {
        tty: bool,
        json: bool,
        env_set: bool,
        suppressed: bool,
        config_set: Option<bool>,
        yes: bool,
    }

    /// One run of [`ask_with`] against `receipt` for `case`, with
    /// `turn_on` standing in for the setter.
    fn run(
        receipt: &Path,
        case: Case,
        turn_on: &mut dyn FnMut() -> anyhow::Result<Vec<String>>,
    ) -> Run {
        let Case {
            tty,
            json,
            env_set,
            suppressed,
            config_set,
            yes,
        } = case;
        let mut err = Vec::new();
        let (mut asked, mut turned_on, mut config_read) = (0, 0, 0);
        let outcome = ask_with(AskSeams {
            tty,
            json,
            env_set,
            suppressed,
            receipt,
            now: at(),
            config_set: &mut || {
                config_read += 1;
                config_set
            },
            answer: &mut || {
                asked += 1;
                yes
            },
            turn_on: &mut || {
                turned_on += 1;
                turn_on()
            },
            err: &mut err,
        });
        Run {
            outcome,
            err: String::from_utf8(err).unwrap(),
            asked,
            turned_on,
            config_read,
        }
    }

    fn on() -> anyhow::Result<Vec<String>> {
        Ok(vec![update::AUTO_ON.to_string()])
    }

    fn stamp(receipt: &Path) -> Option<Stamp> {
        receipt::load(receipt).unwrap().update_check_asked
    }

    #[test]
    fn the_question_text_is_pinned() {
        assert_eq!(
            UPDATE_QUESTION,
            "Check once a day for a newer Crystalline? Nothing is installed without you. [y/N] "
        );
        assert_eq!(
            UPDATE_STAYS_OFF,
            "Daily update check: off (`crystalline update auto on` turns it on)."
        );
        assert_eq!(
            update::AUTO_ON,
            "Update check on. Turn it off with: crystalline update auto off"
        );
    }

    #[test]
    fn should_ask_asks_only_an_interactive_install_nobody_decided_for() {
        assert_eq!(
            should_ask(true, false, false, false, false, false),
            Ask::Question
        );
        assert_eq!(
            should_ask(false, false, false, false, false, false),
            Ask::Hint
        );
        // Each reason for silence on its own, with and without a terminal.
        for tty in [true, false] {
            assert_eq!(
                should_ask(tty, true, false, false, false, false),
                Ask::Silent
            );
            assert_eq!(
                should_ask(tty, false, true, false, false, false),
                Ask::Silent
            );
            assert_eq!(
                should_ask(tty, false, false, true, false, false),
                Ask::Silent
            );
            assert_eq!(
                should_ask(tty, false, false, false, true, false),
                Ask::Silent
            );
            assert_eq!(
                should_ask(tty, false, false, false, false, true),
                Ask::Silent
            );
        }
    }

    #[test]
    fn asks_only_when_stdin_and_stderr_are_terminals() {
        assert!(interactive(true, true));
        assert!(
            !interactive(true, false),
            "stderr to a file: no hidden question"
        );
        assert!(!interactive(false, true));
        assert!(!interactive(false, false));
    }

    #[test]
    fn an_empty_update_check_variable_counts_as_unset() {
        assert!(!env_decided(None));
        assert!(!env_decided(Some("".into())));
        assert!(env_decided(Some("false".into())));
        assert!(env_decided(Some("true".into())));
    }

    #[test]
    fn asks_once_per_machine() {
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        let first = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: false,
            },
            &mut on,
        );
        assert_eq!(first.outcome, AskOutcome::Asked(false));
        assert_eq!(first.asked, 1);
        assert_eq!(stamp(&receipt), Some(at()));
        // A second install (another harness, a project) finds the stamp.
        let second = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: true,
            },
            &mut on,
        );
        assert_eq!(second.outcome, AskOutcome::Silent);
        assert_eq!(second.asked, 0);
        assert_eq!(second.err, "");
        assert_eq!(second.config_read, 0, "the stamp is read before the config");
    }

    #[test]
    fn never_asks_when_update_check_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        // In the config, true or false alike.
        let config = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(true),
                yes: true,
            },
            &mut on,
        );
        assert_eq!(config.outcome, AskOutcome::Silent);
        assert_eq!((config.asked, config.turned_on), (0, 0));
        // In the environment, decided before the config is read.
        let env = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: true,
                suppressed: false,
                config_set: Some(false),
                yes: true,
            },
            &mut on,
        );
        assert_eq!(env.outcome, AskOutcome::Silent);
        assert_eq!((env.asked, env.config_read), (0, 0));
        // A config that does not load is silence too.
        let unloaded = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: None,
                yes: true,
            },
            &mut on,
        );
        assert_eq!(unloaded.outcome, AskOutcome::Silent);
        assert_eq!(unloaded.err, "");
        assert_eq!(stamp(&receipt), None, "nothing recorded");
    }

    #[test]
    fn non_interactive_prints_the_hint_once_and_never_the_question_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        let hint = run(
            &receipt,
            Case {
                tty: false,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: true,
            },
            &mut on,
        );
        assert_eq!(hint.outcome, AskOutcome::Hint);
        assert_eq!(hint.err, format!("{UPDATE_STAYS_OFF}\n"));
        assert_eq!((hint.asked, hint.turned_on), (0, 0));
        assert_eq!(
            stamp(&receipt),
            None,
            "no question stamp, so a later install still asks"
        );
        assert_eq!(
            receipt::load(&receipt).unwrap().update_check_hinted,
            Some(at())
        );
        // A second scripted install stays silent.
        let again = run(
            &receipt,
            Case {
                tty: false,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: true,
            },
            &mut on,
        );
        assert_eq!(again.outcome, AskOutcome::Silent);
        assert_eq!(again.err, "");
        // A later interactive install does ask.
        let later = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: false,
            },
            &mut on,
        );
        assert_eq!(later.outcome, AskOutcome::Asked(false));
    }

    #[test]
    fn json_never_asks() {
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        for tty in [true, false] {
            let json = run(
                &receipt,
                Case {
                    tty,
                    json: true,
                    env_set: false,
                    suppressed: false,
                    config_set: Some(false),
                    yes: true,
                },
                &mut on,
            );
            assert_eq!(json.outcome, AskOutcome::Silent);
            assert_eq!(json.err, "", "no hint beside the JSON either");
            assert_eq!(json.asked, 0);
        }
        assert!(!receipt.exists());
        assert_eq!(ask_update_check(true), AskOutcome::Silent);
    }

    #[test]
    fn each_suppression_is_silent() {
        let none = |_: &str| None;
        let acting = |method| Detection {
            method,
            refusal: None,
        };
        // The environment.
        for name in ["CI", "NO_UPDATE_NOTIFIER"] {
            let env = |asked: &str| (asked == name).then(|| "1".to_string());
            assert!(
                !update::may_offer(&env, &acting(InstallMethod::Tarball)),
                "{name}"
            );
        }
        // Docker, mcpb, an app package, an unofficial build.
        for detection in [
            Detection {
                method: InstallMethod::Docker,
                refusal: Some(Refusal::Docker),
            },
            Detection {
                method: InstallMethod::Mcpb,
                refusal: Some(Refusal::Mcpb),
            },
            acting(InstallMethod::Homebrew).for_build(true, true),
            acting(InstallMethod::Homebrew).for_build(false, false),
        ] {
            assert!(!update::may_offer(&none, &detection), "{detection:?}");
        }
        assert!(update::may_offer(&none, &acting(InstallMethod::Homebrew)));
        // Suppressed: nothing said, nothing read, nothing recorded.
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        for tty in [true, false] {
            let quiet = run(
                &receipt,
                Case {
                    tty,
                    json: false,
                    env_set: false,
                    suppressed: true,
                    config_set: Some(false),
                    yes: true,
                },
                &mut on,
            );
            assert_eq!(quiet.outcome, AskOutcome::Silent);
            assert_eq!(quiet.err, "");
            assert_eq!((quiet.asked, quiet.config_read), (0, 0));
        }
        assert!(!receipt.exists());
    }

    #[test]
    fn yes_writes_update_check_and_the_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        let yes = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: true,
            },
            &mut on,
        );
        assert_eq!(yes.outcome, AskOutcome::Asked(true));
        assert_eq!(yes.turned_on, 1, "the setter update auto on uses");
        assert_eq!(yes.err, format!("{}\n", update::AUTO_ON));
        assert_eq!(stamp(&receipt), Some(at()));
        // A setter that fails names the command instead.
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        let failed = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: true,
            },
            &mut || Err(anyhow::anyhow!("read-only")),
        );
        assert_eq!(failed.outcome, AskOutcome::Asked(true));
        assert!(
            failed.err.contains("read-only") && failed.err.contains("crystalline update auto on"),
            "{}",
            failed.err
        );
    }

    #[test]
    fn no_writes_only_the_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        // An earlier install's rows stay as they were.
        let mut book = receipt::Receipt::default();
        book.upsert(receipt::InstallRecord {
            harness: "claude-code".to_string(),
            scope: "user".to_string(),
            project_path: None,
            version: "0.33.0".to_string(),
            parts: receipt::Parts {
                mcp: true,
                hooks: true,
                skills: true,
            },
            skills: Vec::new(),
            ..Default::default()
        });
        receipt::save(&receipt, &book).unwrap();
        let no = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: false,
            },
            &mut on,
        );
        assert_eq!(no.outcome, AskOutcome::Asked(false));
        assert_eq!(no.turned_on, 0, "the config is not touched");
        assert_eq!(no.err, format!("{UPDATE_STAYS_OFF}\n"));
        let loaded = receipt::load(&receipt).unwrap();
        assert_eq!(loaded.update_check_asked, Some(at()));
        assert_eq!(loaded.installs.len(), 1);
        assert_eq!(loaded.installs[0].version, "0.33.0");
    }

    #[test]
    fn yes_on_a_deb_service_names_etc_default() {
        let root = tempfile::tempdir().unwrap();
        let unit = root.path().join("lib/systemd/system/crystalline.service");
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, "[Service]\n").unwrap();
        let deb = Detection {
            method: InstallMethod::Deb,
            refusal: None,
        };
        let data =
            serde_json::json!({ "key": "update.check", "value": "true", "source": "config" });
        let dir = tempfile::tempdir().unwrap();
        let receipt = dir.path().join("installs.json");
        let yes = run(
            &receipt,
            Case {
                tty: true,
                json: false,
                env_set: false,
                suppressed: false,
                config_set: Some(false),
                yes: true,
            },
            &mut || Ok(update::auto_lines(&data, &deb, root.path(), true)),
        );
        assert_eq!(yes.outcome, AskOutcome::Asked(true));
        let lines: Vec<&str> = yes.err.lines().collect();
        assert_eq!(lines[0], update::AUTO_ON);
        assert!(
            lines[1].contains("/etc/default/crystalline")
                && lines[1].contains("CRYSTALLINE_UPDATE_CHECK=true"),
            "{}",
            yes.err
        );
        // Without the unit, no service line.
        let bare = tempfile::tempdir().unwrap();
        assert_eq!(
            update::auto_lines(&data, &deb, bare.path(), true),
            vec![update::AUTO_ON.to_string()]
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    // --- MCP registration ----------------------------------------------------

    /// Every arm registers the server with `--harness <id>`, and every arm
    /// puts the command after a `--` separator.
    ///
    /// The separator is the whole finding behind this change. Codex and
    /// Copilot always emitted one. The Claude Code arm did not, and its own
    /// documentation says that without `--` it parses the server's flags as
    /// its own options, so `--harness` appended to the old form would have
    /// been eaten by `claude mcp add` rather than reaching the server.
    /// Verified against `claude` 2.1.228 before this was written: the stored
    /// entry reads back `Command: crystalline`, `Args: mcp --harness
    /// claude-code`.
    #[test]
    fn every_mcp_add_form_separates_the_command_and_names_the_harness() {
        assert_eq!(
            mcp_add_args(HarnessKind::ClaudeCode, false),
            vec![
                "mcp",
                "add",
                "crystalline",
                "--scope",
                "user",
                "--",
                "crystalline",
                "mcp",
                "--harness",
                "claude-code",
            ]
        );
        assert_eq!(
            mcp_add_args(HarnessKind::ClaudeCode, true)[4],
            "project",
            "the scope still follows --project"
        );
        for harness in [HarnessKind::Codex, HarnessKind::Copilot] {
            assert_eq!(
                mcp_add_args(harness, false),
                vec![
                    "mcp",
                    "add",
                    "crystalline",
                    "--",
                    "crystalline",
                    "mcp",
                    "--harness",
                    harness.id(),
                ]
            );
        }
    }

    /// The removal half of a repair names the same scope the add writes, or
    /// the CLI removes from whichever scope happens to hold the name.
    #[test]
    fn the_remove_form_is_scoped_the_same_way_the_add_is() {
        assert_eq!(
            mcp_remove_args(HarnessKind::ClaudeCode, false),
            vec!["mcp", "remove", "crystalline", "--scope", "user"]
        );
        assert_eq!(
            mcp_remove_args(HarnessKind::ClaudeCode, true),
            vec!["mcp", "remove", "crystalline", "--scope", "project"]
        );
        assert_eq!(
            mcp_remove_args(HarnessKind::Codex, false),
            vec!["mcp", "remove", "crystalline"]
        );
    }

    /// The command a user is handed when the CLI is missing is the command we
    /// would have run, scope included: a printed removal that names no scope
    /// takes whichever one happens to hold the name.
    #[test]
    fn the_printed_removal_names_the_same_scope_the_run_one_does() {
        assert_eq!(
            mcp_remove_command(HarnessKind::ClaudeCode, false),
            "claude mcp remove crystalline --scope user"
        );
        assert_eq!(
            mcp_remove_command(HarnessKind::ClaudeCode, true),
            "claude mcp remove crystalline --scope project"
        );
        assert_eq!(
            mcp_remove_command(HarnessKind::Copilot, true),
            format!("{} mcp remove crystalline", HarnessKind::Copilot.cli()),
            "a harness with one scope is printed without one"
        );
    }

    /// The read-back format, captured verbatim from `claude` 2.1.228 rather
    /// than imagined. Args come back space joined, which is why an entry that
    /// is not exactly one of our two known shapes is left alone rather than
    /// rewritten: the original quoting is already gone.
    #[test]
    fn the_claude_read_back_parses_every_field_the_command_prints() {
        let stdout = "crystalline:\n  Scope: User config (available in all your projects)\n  Status: \u{2718} Failed to connect\n  Issue: CONNECTION_CLOSED: Connection closed\n  Type: stdio\n  Command: crystalline\n  Args: mcp --harness claude-code\n  Environment:\n\nTo remove this server, run: claude mcp remove crystalline -s user\n";
        let entry = parse_claude_mcp_get(stdout).expect("the verified format parses");
        assert_eq!(entry.scope, "user config (available in all your projects)");
        assert_eq!(entry.transport, "stdio");
        assert_eq!(entry.command, "crystalline");
        assert_eq!(entry.args, vec!["mcp", "--harness", "claude-code"]);
        assert!(
            entry.env.is_empty(),
            "an empty Environment: block reads as empty, and the trailing \
             sentence after the blank line is not mistaken for its content: {:?}",
            entry.env
        );

        // The block's contents, including a value carrying a colon of its own.
        let with_env = stdout.replace(
            "  Environment:\n",
            "  Environment:\n    CRYSTALLINE_SKILLS_SERVE=true\n    FOO=a:b\n",
        );
        assert_eq!(
            parse_claude_mcp_get(&with_env).unwrap().env,
            vec!["CRYSTALLINE_SKILLS_SERVE=true", "FOO=a:b"]
        );

        // An http entry prints URL and Headers and no command at all, so it
        // never reads as a half-parsed stdio entry.
        let http = "crystalline:\n  Scope: User config (available in all your projects)\n  Status: \u{2718} Failed to connect\n  Type: http\n  URL: https://example.test/mcp\n  Headers:\n    Authorization: Bearer x\n";
        assert!(parse_claude_mcp_get(http).is_none());

        // Anything missing a field it needs is unreadable, which is a refusal
        // to repair rather than a licence to overwrite.
        assert!(parse_claude_mcp_get("").is_none());
        assert!(parse_claude_mcp_get("crystalline:\n  Command: crystalline\n").is_none());
        assert!(parse_claude_mcp_get("No MCP server named \"crystalline\".").is_none());
        assert!(
            parse_claude_mcp_get(&stdout.replace("  Type: stdio\n", "")).is_none(),
            "a format without the transport is a format we have not verified"
        );
    }

    /// **F-5.1 red.** An entry carrying an environment block parses to exactly
    /// the flagless command we would repair, so remove-then-add destroys the
    /// user's environment with no message at all. Constructed from live
    /// `claude mcp get` output.
    #[test]
    fn an_entry_with_an_environment_block_is_never_repaired() {
        let stdout = "crystalline:\n  Scope: User config (available in all your projects)\n  Status: \u{2714} Connected\n  Type: stdio\n  Command: crystalline\n  Args: mcp\n  Environment:\n    CRYSTALLINE_SKILLS_SERVE=true\n    FOO=bar\n\nTo remove this server, run: claude mcp remove crystalline -s user\n";
        let entry = parse_claude_mcp_get(stdout).expect("the format parses");
        assert_eq!(
            mcp_repair(&entry, HarnessKind::ClaudeCode, false),
            McpRepair::LeaveAlone,
            "an environment block is a customisation, and remove-then-add would \
             destroy it silently"
        );
    }

    /// The repair decision table. Only one row acts.
    #[test]
    fn only_our_own_flagless_entry_in_our_own_scope_is_repaired() {
        let entry = |scope: &str, command: &str, args: &[&str]| StoredMcpEntry {
            scope: scope.to_string(),
            transport: "stdio".to_string(),
            command: command.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: Vec::new(),
        };
        let user = "user config (available in all your projects)";

        // The row this whole repair exists for: an install predating the flag.
        assert_eq!(
            mcp_repair(
                &entry(user, "crystalline", &["mcp"]),
                HarnessKind::ClaudeCode,
                false
            ),
            McpRepair::Repair
        );
        // Already correct: rerunning `crystalline install` leaves it alone,
        // which is the idempotence docs/setup/claude-code.md promises.
        assert_eq!(
            mcp_repair(
                &entry(user, "crystalline", &["mcp", "--harness", "claude-code"]),
                HarnessKind::ClaudeCode,
                false
            ),
            McpRepair::UpToDate
        );
        // A scope we would not write. Repairing is remove-then-add, so this
        // would silently migrate somebody's own local entry into user scope.
        assert_eq!(
            mcp_repair(
                &entry("local config", "crystalline", &["mcp"]),
                HarnessKind::ClaudeCode,
                false
            ),
            McpRepair::LeaveAlone
        );
        assert_eq!(
            mcp_repair(
                &entry(user, "crystalline", &["mcp"]),
                HarnessKind::ClaudeCode,
                true
            ),
            McpRepair::LeaveAlone,
            "a --project install must not adopt the user-scope entry"
        );
        // Customisations: a wrapper, an absolute path, an extra flag, a
        // different harness id. All left exactly as they are.
        for stored in [
            entry(user, "/opt/bin/crystalline", &["mcp"]),
            entry(user, "uvx", &["crystalline", "mcp"]),
            entry(user, "crystalline", &["mcp", "--read-only"]),
            entry(user, "crystalline", &["mcp", "--harness", "codex"]),
            entry(user, "crystalline", &[]),
            StoredMcpEntry {
                env: vec!["FOO=bar".to_string()],
                ..entry(user, "crystalline", &["mcp"])
            },
            StoredMcpEntry {
                transport: "http".to_string(),
                ..entry(user, "crystalline", &["mcp"])
            },
        ] {
            assert_eq!(
                mcp_repair(&stored, HarnessKind::ClaudeCode, false),
                McpRepair::LeaveAlone,
                "{stored:?}"
            );
        }
    }

    /// Both new statuses say what actually happened, and the loud one says
    /// that there is no registration right now.
    #[test]
    fn the_new_mcp_statuses_render_for_a_human() {
        let customised = McpReport::new(
            "already-present-customised",
            Some("claude mcp remove crystalline --scope user && claude mcp add ...".into()),
        );
        let line = mcp_line(&customised);
        assert!(line.contains("left as it is"), "{line}");
        assert!(
            line.contains("mcp remove crystalline --scope user && claude mcp add"),
            "the printed command has to remove first, because these CLIs refuse \
             a same-name add: {line}"
        );

        let failed = McpReport::new("repair-failed", Some("claude ...".into()));
        let line = mcp_line(&failed);
        assert!(
            line.contains("no registration right now"),
            "the user has to learn their working entry is gone: {line}"
        );
        assert!(line.contains("claude ..."), "{line}");

        assert!(mcp_line(&McpReport::new("repaired", None)).contains("re-registered"));
    }

    /// Build a settings object from a JSON literal, panicking if it is not an
    /// object (a test-only convenience).
    fn root(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// The two commands `install` writes for Claude Code, the harness the
    /// merged-file tests stand in for. Spelled through the same helper the
    /// install path uses, so a change to the spelling reaches every test at
    /// once rather than being retyped in twenty places.
    fn cc() -> [String; 2] {
        managed_hook_commands(HarnessKind::ClaudeCode)
    }

    // --- ownership recognition -----------------------------------------------

    /// The profile harnesses accept an absolute program; the legacy three do
    /// not, and must not start to: a hand-written absolute hook in a Claude
    /// Code file is somebody else's, kept byte for byte by install and
    /// uninstall alike.
    #[test]
    fn a_legacy_install_leaves_an_absolute_spelled_hook_alone() {
        // An absolute program on this platform: a Unix path is not absolute
        // on Windows, where the test would then prove nothing.
        let command = format!("{} prompt system", crate::harness_command::TEST_PROGRAM);
        let mut root: Map<String, Value> = serde_json::from_value(json!({
            "hooks": { "SessionStart": [ { "hooks": [ { "type": "command", "command": command } ] } ] }
        }))
        .unwrap();
        let before = root["hooks"]["SessionStart"][0].clone();
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        assert_eq!(root["hooks"]["SessionStart"][0], before, "not rewritten");
        assert_eq!(
            root["hooks"]["SessionStart"].as_array().unwrap().len(),
            2,
            "ours appended beside it"
        );
        assert!(remove_managed_hooks(&mut root));
        assert_eq!(
            root["hooks"]["SessionStart"],
            json!([before]),
            "and not removed"
        );
    }

    /// Ownership is decided on leading words, so every spelling any release
    /// has written is ours - and a longer word starting with one of them is
    /// not. `crystalline hook stopwatch` is the whole reason the boundary is
    /// a space rather than a bare `starts_with`.
    #[test]
    fn ownership_reads_leading_words_and_stops_at_a_word_boundary() {
        for ours in [
            SESSION_START_COMMAND,
            STOP_COMMAND,
            SESSION_START_COMMAND_COPILOT,
            "crystalline prompt system --harness claude-code",
            "crystalline hook stop --harness codex",
            "crystalline prompt system --format copilot --harness copilot",
            "crystalline hook stop --harness from-a-future-release",
            "crystalline prompt system --workspace /repo",
        ] {
            assert!(
                managed_command_kind(ours).is_some(),
                "ours by leading words: {ours}"
            );
        }
        for theirs in [
            "crystalline hook stopwatch",
            "crystalline prompt systemd",
            "run crystalline prompt system please",
            "crystalline",
            "crystalline verify",
        ] {
            assert_eq!(managed_command_kind(theirs), None, "not ours: {theirs}");
        }
        assert_eq!(
            managed_command_kind("crystalline hook stop --harness codex"),
            Some(ManagedCommand::Stop)
        );
        assert_eq!(
            managed_command_kind(SESSION_START_COMMAND_COPILOT),
            Some(ManagedCommand::SessionStart)
        );
    }

    /// Rewriting is the narrow half: only a spelling this project itself has
    /// ever written may be replaced in place. Anything else that is ours by
    /// leading words is left byte-identical, flags and all.
    #[test]
    fn only_a_spelling_we_wrote_may_be_rewritten() {
        for ours in [
            SESSION_START_COMMAND,
            STOP_COMMAND,
            SESSION_START_COMMAND_COPILOT,
            "crystalline prompt system --harness claude-code",
            "crystalline prompt system --format copilot --harness copilot",
            "crystalline hook stop --harness codex",
        ] {
            assert!(is_own_spelling(ours), "we wrote this spelling: {ours}");
        }
        for theirs in [
            "crystalline prompt system --workspace /repo",
            "crystalline hook stop --harness pretend-harness",
            "crystalline hook stop --harness claude-code --quiet",
            "crystalline hook stop --verbose",
            "crystalline hook stopwatch",
        ] {
            assert!(
                !is_own_spelling(theirs),
                "never rewritten out from under its author: {theirs}"
            );
        }
    }

    /// The prompt command's own rewrite-eligibility case: the bare spelling
    /// and every known harness's `--harness <id>` form are ours to rewrite,
    /// but a harness id this binary does not know, or a trailing flag we
    /// never wrote, is not.
    #[test]
    fn is_own_spelling_accepts_the_prompt_command_with_a_known_harness_only() {
        for ours in [
            PROMPT_COMMAND,
            "crystalline hook prompt --harness claude-code",
            "crystalline hook prompt --harness codex",
            "crystalline hook prompt --harness copilot",
        ] {
            assert!(is_own_spelling(ours), "we wrote this spelling: {ours}");
        }
        for theirs in [
            "crystalline hook prompt --harness from-a-future-release",
            "crystalline hook prompt --workspace /repo",
            "crystalline hook prompt --harness claude-code --quiet",
        ] {
            assert!(
                !is_own_spelling(theirs),
                "never rewritten out from under its author: {theirs}"
            );
        }
    }

    /// Each harness's pair carries its own id, and the Copilot routing form
    /// keeps `--format copilot` beside the new flag rather than folding into
    /// it.
    #[test]
    fn the_managed_commands_name_their_harness() {
        assert_eq!(
            managed_hook_commands(HarnessKind::ClaudeCode),
            [
                "crystalline prompt system --harness claude-code".to_string(),
                "crystalline hook stop --harness claude-code".to_string(),
            ]
        );
        assert_eq!(
            managed_hook_commands(HarnessKind::Codex),
            [
                "crystalline prompt system --harness codex".to_string(),
                "crystalline hook stop --harness codex".to_string(),
            ]
        );
        assert_eq!(
            managed_hook_commands(HarnessKind::Copilot),
            [
                "crystalline prompt system --format copilot --harness copilot".to_string(),
                "crystalline hook stop --harness copilot".to_string(),
            ]
        );
        for harness in [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Copilot,
        ] {
            for command in managed_hook_commands(harness) {
                assert!(
                    is_own_spelling(&command),
                    "what install writes is what a later version may rewrite: {command}"
                );
            }
        }
    }

    /// Ruled 2026-09-21: Copilot's prompt hook is written too, in the same
    /// shape as the other two harnesses, as forward compatibility - only
    /// `crystalline doctor` marks its copy inert, never `prompt_hook_command`
    /// itself.
    #[test]
    fn prompt_hook_command_is_some_for_copilot_too() {
        assert_eq!(
            prompt_hook_command(HarnessKind::Copilot),
            Some("crystalline hook prompt --harness copilot".to_string())
        );
        for harness in [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Copilot,
        ] {
            let command = prompt_hook_command(harness).unwrap();
            assert!(
                command.ends_with(&format!("--harness {}", harness.id())),
                "every harness gets the same shape: {command}"
            );
            assert!(is_own_spelling(&command));
        }
    }

    /// The one predicate `doctor` reads to decide whether a present prompt
    /// hook is worth an "inert" note and whether it counts toward "partial
    /// setup": Copilot alone answers `false` today, whether or not it also
    /// answers `Some` from `prompt_hook_command` (the two questions are
    /// separate - a harness could in principle get an entry written and
    /// still not have that entry do anything).
    #[test]
    fn prompt_hook_output_is_honoured_is_false_for_copilot_alone() {
        assert!(prompt_hook_output_is_honoured(HarnessKind::ClaudeCode));
        assert!(prompt_hook_output_is_honoured(HarnessKind::Codex));
        assert!(!prompt_hook_output_is_honoured(HarnessKind::Copilot));
    }

    #[test]
    fn add_creates_every_group_and_is_idempotent() {
        let [start, stop] = cc();
        let prompt = prompt_hook_command(HarnessKind::ClaudeCode).unwrap();
        let mut root = Map::new();
        assert!(
            add_managed_hooks(&mut root, HarnessKind::ClaudeCode),
            "first add changes the root"
        );
        assert!(hook_present(&root, "SessionStart", SESSION_START_COMMAND));
        assert!(hook_present(&root, "Stop", STOP_COMMAND));
        assert!(hook_present(&root, "UserPromptSubmit", PROMPT_COMMAND));
        // The exact managed shape, matcher, harness flag and timeout included.
        assert_eq!(
            root["hooks"]["SessionStart"][0]["matcher"],
            SESSION_START_MATCHER
        );
        assert_eq!(
            root["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            start.as_str()
        );
        assert_eq!(root["hooks"]["SessionStart"][0]["hooks"][0]["timeout"], 10);
        assert_eq!(
            root["hooks"]["Stop"][0]["hooks"][0]["command"],
            stop.as_str()
        );
        // A Stop group carries no matcher.
        assert!(root["hooks"]["Stop"][0].get("matcher").is_none());
        // The prompt group: no matcher, its own narrower timeout.
        assert!(
            root["hooks"]["UserPromptSubmit"][0]
                .get("matcher")
                .is_none()
        );
        assert_eq!(
            root["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
            prompt.as_str()
        );
        assert_eq!(
            root["hooks"]["UserPromptSubmit"][0]["hooks"][0]["timeout"],
            5
        );
        // Second add is a no-op: the rewrite compares before it assigns.
        assert!(
            !add_managed_hooks(&mut root, HarnessKind::ClaudeCode),
            "second add must not change the root"
        );
    }

    /// The upgrade case, and the whole point of the parametrized command: a
    /// settings file written before `--harness` existed ends with exactly one
    /// hook per event, carrying the current spelling, under whatever matcher
    /// it already had. A file from before the prompt hook existed at all
    /// carries neither group nor event for it, so the healed file gains a
    /// brand new `UserPromptSubmit` group rather than rewriting one in
    /// place - `a_bare_prompt_command_is_rewritten_in_place_too` below is
    /// the rewrite-in-place case for that hook specifically.
    #[test]
    fn a_bare_command_from_an_older_release_is_rewritten_in_place() {
        let [start, stop] = cc();
        let prompt = prompt_hook_command(HarnessKind::ClaudeCode).unwrap();
        let mut root = root(json!({
            "hooks": {
                "SessionStart": [
                    { "matcher": SESSION_START_MATCHER, "hooks": [ { "type": "command", "command": SESSION_START_COMMAND, "timeout": 10 } ] }
                ],
                "Stop": [
                    { "hooks": [ { "type": "command", "command": STOP_COMMAND, "timeout": 10 } ] }
                ]
            }
        }));
        assert!(
            add_managed_hooks(&mut root, HarnessKind::ClaudeCode),
            "an older spelling is a change"
        );
        let session_start = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(session_start.len(), 1, "no second SessionStart group");
        assert_eq!(session_start[0]["hooks"][0]["command"], start.as_str());
        let stop_groups = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop_groups.len(), 1, "no second Stop group");
        assert_eq!(stop_groups[0]["hooks"][0]["command"], stop.as_str());
        // The third group is entirely new for this file, gained on the same pass.
        let prompt_groups = root["hooks"]["UserPromptSubmit"].as_array().unwrap();
        assert_eq!(prompt_groups.len(), 1, "exactly one UserPromptSubmit group");
        assert_eq!(prompt_groups[0]["hooks"][0]["command"], prompt.as_str());
        // And the healed file is stable: a second pass changes nothing.
        assert!(!add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
    }

    /// The prompt hook's own rewrite-in-place case, symmetric to the
    /// SessionStart/Stop one above: a bare `crystalline hook prompt` group
    /// under the harness's current spelling gains the `--harness` flag in
    /// place, never a second group appended beside it.
    #[test]
    fn a_bare_prompt_command_is_rewritten_in_place_too() {
        let prompt = prompt_hook_command(HarnessKind::ClaudeCode).unwrap();
        let mut root = root(json!({
            "hooks": {
                "UserPromptSubmit": [
                    { "hooks": [ { "type": "command", "command": PROMPT_COMMAND, "timeout": 5 } ] }
                ]
            }
        }));
        assert!(
            add_managed_hooks(&mut root, HarnessKind::ClaudeCode),
            "an older spelling is a change"
        );
        let prompt_groups = root["hooks"]["UserPromptSubmit"].as_array().unwrap();
        assert_eq!(prompt_groups.len(), 1, "no second UserPromptSubmit group");
        assert_eq!(prompt_groups[0]["hooks"][0]["command"], prompt.as_str());
        // Stable on a second pass.
        assert!(!add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
    }

    /// A hook of ours carrying flags we never wrote is somebody's own
    /// invocation: counted present, so nothing is appended beside it, and left
    /// byte-identical, so the flags its author meant are not dropped. It is
    /// still ours to remove on uninstall.
    #[test]
    fn a_hand_written_variant_is_recognized_but_never_rewritten() {
        let hand_written = "crystalline prompt system --workspace /repo";
        let mut root = root(json!({
            "hooks": {
                "SessionStart": [
                    { "matcher": "startup", "hooks": [ { "type": "command", "command": hand_written } ] }
                ]
            }
        }));
        assert!(
            add_managed_hooks(&mut root, HarnessKind::ClaudeCode),
            "only the Stop group is new"
        );
        let session_start = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(session_start.len(), 1, "no duplicate beside it");
        assert_eq!(
            session_start[0]["hooks"][0]["command"], hand_written,
            "a flag we never wrote is never dropped"
        );
        assert!(remove_managed_hooks(&mut root));
        assert!(
            !root.contains_key("hooks"),
            "it is still ours to take back out on uninstall"
        );
    }

    #[test]
    fn add_is_matcher_insensitive_for_an_existing_recipe() {
        // The hand-written recipe from docs/learning-loop.md: the same command under a plain
        // "startup" matcher, no timeout.
        let mut root = root(json!({
            "hooks": {
                "SessionStart": [
                    { "matcher": "startup", "hooks": [ { "type": "command", "command": SESSION_START_COMMAND } ] }
                ]
            }
        }));
        let changed = add_managed_hooks(&mut root, HarnessKind::ClaudeCode);
        // Only the Stop hook is new; SessionStart is already present, so its
        // group is kept with its own matcher and only the command spelling is
        // brought up to date.
        assert!(changed);
        let session_start = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(
            session_start.len(),
            1,
            "no duplicate SessionStart group is added"
        );
        assert_eq!(session_start[0]["matcher"], "startup");
        assert_eq!(session_start[0]["hooks"][0]["command"], cc()[0].as_str());
        assert!(hook_present(&root, "Stop", STOP_COMMAND));
    }

    #[test]
    fn add_preserves_foreign_events_and_appends_after_them() {
        let mut root = root(json!({
            "hooks": {
                "PreToolUse": [
                    { "matcher": "Bash", "hooks": [ { "type": "command", "command": "echo hi" } ] }
                ],
                "Stop": [
                    { "hooks": [ { "type": "command", "command": "my-own-stop" } ] }
                ]
            }
        }));
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        // Foreign PreToolUse survives verbatim.
        assert_eq!(
            root["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "echo hi"
        );
        // The foreign Stop group stays first, ours is appended after it.
        let stop = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2);
        assert_eq!(stop[0]["hooks"][0]["command"], "my-own-stop");
        assert_eq!(stop[1]["hooks"][0]["command"], cc()[1].as_str());
        assert!(hook_present(&root, "SessionStart", SESSION_START_COMMAND));
    }

    #[test]
    fn remove_deletes_managed_and_prunes_the_hooks_object() {
        let mut root = Map::new();
        add_managed_hooks(&mut root, HarnessKind::ClaudeCode);
        assert!(remove_managed_hooks(&mut root));
        assert!(
            !root.contains_key("hooks"),
            "a hooks object holding only managed groups is pruned entirely"
        );
    }

    #[test]
    fn remove_managed_hooks_strips_the_prompt_group_and_prunes_the_event() {
        let mut root = root(json!({
            "hooks": {
                "UserPromptSubmit": [
                    { "hooks": [ { "type": "command", "command": PROMPT_COMMAND } ] }
                ]
            }
        }));
        assert!(remove_managed_hooks(&mut root));
        assert!(
            !root.contains_key("hooks"),
            "the emptied UserPromptSubmit event is pruned along with the hooks object"
        );
    }

    #[test]
    fn add_managed_hooks_adds_subagent_start_for_claude_code() {
        let mut root = Map::new();
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        let groups = root["hooks"]["SubagentStart"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert!(
            groups[0].get("matcher").is_none(),
            "the SubagentStart group carries no matcher"
        );
        assert_eq!(
            groups[0]["hooks"],
            json!([ {
                "type": "command",
                "command": "crystalline hook stop --harness claude-code",
                "timeout": 5
            } ])
        );
    }

    #[test]
    fn add_managed_hooks_is_idempotent_with_subagent_start() {
        let mut root = Map::new();
        add_managed_hooks(&mut root, HarnessKind::ClaudeCode);
        let first = serde_json::to_vec(&root).unwrap();
        assert!(!add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        assert_eq!(serde_json::to_vec(&root).unwrap(), first);
    }

    #[test]
    fn no_subagent_start_for_other_harnesses() {
        for harness in [HarnessKind::Codex, HarnessKind::Copilot] {
            let mut root = Map::new();
            add_managed_hooks(&mut root, harness);
            assert!(
                !root["hooks"]
                    .as_object()
                    .unwrap()
                    .contains_key("SubagentStart"),
                "{harness:?} gets no SubagentStart group"
            );
        }
    }

    #[test]
    fn stop_group_does_not_count_for_subagent_start() {
        let mut root = root(json!({
            "hooks": {
                "Stop": [
                    { "hooks": [ { "type": "command", "command": "crystalline hook stop --harness claude-code", "timeout": 10 } ] }
                ]
            }
        }));
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        assert!(hook_present(&root, "SubagentStart", STOP_COMMAND));
        assert_eq!(root["hooks"]["Stop"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn an_edited_subagent_start_group_is_left_alone() {
        let edited = json!([
            {
                "matcher": "Explore",
                "hooks": [ { "type": "command", "command": "crystalline hook stop --harness claude-code", "timeout": 30 } ]
            }
        ]);
        let mut root = root(json!({ "hooks": { "SubagentStart": edited.clone() } }));
        add_managed_hooks(&mut root, HarnessKind::ClaudeCode);
        assert_eq!(root["hooks"]["SubagentStart"], edited);
    }

    #[test]
    fn remove_managed_hooks_strips_subagent_start() {
        let mut root = root(json!({
            "hooks": {
                "SubagentStart": [
                    { "hooks": [ { "type": "command", "command": "crystalline hook stop --harness claude-code", "timeout": 5 } ] },
                    { "hooks": [ { "type": "command", "command": "my-own-subagent-hook" } ] }
                ]
            }
        }));
        assert!(remove_managed_hooks(&mut root));
        assert_eq!(
            root["hooks"]["SubagentStart"],
            json!([ { "hooks": [ { "type": "command", "command": "my-own-subagent-hook" } ] } ]),
            "a person's own SubagentStart hook stays"
        );

        let mut only_ours = Map::new();
        add_managed_hooks(&mut only_ours, HarnessKind::ClaudeCode);
        assert!(remove_managed_hooks(&mut only_ours));
        assert!(
            !only_ours.contains_key("hooks"),
            "the emptied SubagentStart event is pruned with the rest"
        );
    }

    #[test]
    fn remove_preserves_foreign_events_and_drops_only_ours() {
        let mut root = root(json!({
            "hooks": {
                "PreToolUse": [
                    { "hooks": [ { "type": "command", "command": "echo hi" } ] }
                ]
            }
        }));
        add_managed_hooks(&mut root, HarnessKind::ClaudeCode);
        assert!(remove_managed_hooks(&mut root));
        assert!(!hook_present(&root, "SessionStart", SESSION_START_COMMAND));
        assert!(!hook_present(&root, "Stop", STOP_COMMAND));
        assert!(
            !root["hooks"]
                .as_object()
                .unwrap()
                .contains_key("SessionStart"),
            "the emptied SessionStart event is pruned"
        );
        // Foreign event untouched.
        assert_eq!(
            root["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "echo hi"
        );
    }

    #[test]
    fn remove_strips_only_the_managed_hook_from_a_shared_group() {
        // A single group whose hooks array holds both our command and a
        // foreign one: only ours is stripped, the group survives.
        let mut root = root(json!({
            "hooks": {
                "Stop": [
                    { "hooks": [
                        { "type": "command", "command": STOP_COMMAND },
                        { "type": "command", "command": "other" }
                    ] }
                ]
            }
        }));
        assert!(remove_managed_hooks(&mut root));
        let stop = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1, "the group is kept for its foreign hook");
        let hooks = stop[0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["command"], "other");
    }

    #[test]
    fn remove_is_matcher_insensitive_for_a_hand_written_recipe() {
        let mut root = root(json!({
            "hooks": {
                "SessionStart": [
                    { "matcher": "startup", "hooks": [ { "type": "command", "command": SESSION_START_COMMAND } ] }
                ]
            }
        }));
        assert!(remove_managed_hooks(&mut root));
        assert!(
            !root.contains_key("hooks"),
            "the hand-written recipe is recognized and removed"
        );
    }

    #[test]
    fn remove_on_a_root_without_our_hooks_is_a_no_op() {
        let mut root = root(json!({
            "hooks": {
                "PreToolUse": [
                    { "hooks": [ { "type": "command", "command": "echo hi" } ] }
                ]
            }
        }));
        let before = root.clone();
        assert!(
            !remove_managed_hooks(&mut root),
            "nothing managed to remove"
        );
        assert_eq!(root, before, "a no-op removal changes nothing");
    }

    #[test]
    fn add_leaves_unrelated_top_level_keys_alone() {
        let mut root = root(json!({
            "model": "opus",
            "permissions": { "allow": ["Bash"] }
        }));
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        assert_eq!(root["model"], "opus");
        assert_eq!(root["permissions"]["allow"][0], "Bash");
        assert!(hook_present(&root, "SessionStart", SESSION_START_COMMAND));
    }

    // --- hostile shapes: the foreign-data-preservation guarantee ------------
    //
    // Every case below feeds the merge and removal a settings shape a person or
    // another tool could plausibly leave behind that is not the shape the code
    // expects. None of these foreign values may ever be coerced, dropped or
    // otherwise disturbed. These lock that in against future regressions.

    #[test]
    fn add_and_remove_leave_a_scalar_hooks_value_untouched() {
        // `hooks` itself is a scalar, a shape ensure_group refuses to coerce.
        // Both directions no-op and the foreign value survives verbatim.
        let mut root = root(json!({ "hooks": 5 }));
        let before = root.clone();
        assert!(
            !add_managed_hooks(&mut root, HarnessKind::ClaudeCode),
            "a scalar hooks value blocks the add"
        );
        assert_eq!(
            root, before,
            "add leaves the foreign scalar hooks value alone"
        );
        assert!(
            !remove_managed_hooks(&mut root),
            "nothing managed lives under a scalar hooks value"
        );
        assert_eq!(
            root, before,
            "remove leaves the foreign scalar hooks value alone"
        );
    }

    #[test]
    fn add_and_remove_leave_a_foreign_scalar_event_value_untouched() {
        // A scalar under a known event name: ensure_group will not coerce it,
        // so the foreign string survives even though a fresh Stop group lands
        // beside it, and remove strips that Stop group again untouched.
        let mut root = root(json!({ "hooks": { "SessionStart": "not-an-array" } }));
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        assert_eq!(
            root["hooks"]["SessionStart"], "not-an-array",
            "add never coerces the foreign scalar event value"
        );
        assert!(remove_managed_hooks(&mut root));
        assert_eq!(
            root["hooks"]["SessionStart"], "not-an-array",
            "remove never coerces the foreign scalar event value"
        );
    }

    #[test]
    fn add_and_remove_preserve_foreign_non_group_entries_in_an_event_array() {
        // An event array salted with a string, a number and a null beside a
        // foreign object group: every one is a foreign entry ours must survive.
        let foreign = json!([
            "a-string",
            42,
            null,
            { "matcher": "x", "hooks": [ { "type": "command", "command": "foreign" } ] }
        ]);
        let mut root = root(json!({ "hooks": { "SessionStart": foreign } }));
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        let groups = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(groups[0], "a-string");
        assert_eq!(groups[1], 42);
        assert!(groups[2].is_null());
        assert_eq!(groups[3]["hooks"][0]["command"], "foreign");
        assert_eq!(groups[4]["hooks"][0]["command"], cc()[0].as_str());
        // Remove strips only our appended group; the four foreign entries stay
        // in place and in order.
        assert!(remove_managed_hooks(&mut root));
        assert_eq!(
            root["hooks"]["SessionStart"],
            json!([
                "a-string",
                42,
                null,
                { "matcher": "x", "hooks": [ { "type": "command", "command": "foreign" } ] }
            ])
        );
    }

    #[test]
    fn add_and_remove_preserve_groups_with_a_missing_or_non_array_hooks_key() {
        // Two malformed groups: one with no `hooks` key, one whose `hooks` is a
        // number. Neither is read as running our command and neither is
        // disturbed by add or by remove.
        let mut root = root(json!({
            "hooks": {
                "SessionStart": [
                    { "matcher": "x" },
                    { "hooks": 7 }
                ]
            }
        }));
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        let groups = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(groups[0], json!({ "matcher": "x" }));
        assert_eq!(groups[1], json!({ "hooks": 7 }));
        assert_eq!(groups[2]["hooks"][0]["command"], cc()[0].as_str());
        assert!(remove_managed_hooks(&mut root));
        assert_eq!(
            root["hooks"]["SessionStart"],
            json!([ { "matcher": "x" }, { "hooks": 7 } ]),
            "both malformed groups are treated as foreign and kept verbatim"
        );
    }

    #[test]
    fn remove_preserves_a_hook_whose_command_is_not_a_string() {
        // A hook object whose `command` is a number is not one of ours, so a
        // group holding it beside our managed hook keeps the odd hook when ours
        // is stripped.
        let mut root = root(json!({
            "hooks": {
                "Stop": [
                    { "hooks": [
                        { "type": "command", "command": 42 },
                        { "type": "command", "command": STOP_COMMAND }
                    ] }
                ]
            }
        }));
        assert!(remove_managed_hooks(&mut root));
        let stop = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1, "the group survives for its foreign hook");
        let hooks = stop[0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["command"], 42, "the numeric-command hook is kept");
    }

    #[test]
    fn a_command_that_only_contains_ours_is_never_matched() {
        // Presence reads the command's leading words, never a substring: a
        // foreign command with our routing command embedded in the middle of it
        // is neither counted as present by add nor pulled out by remove.
        let foreign_cmd = "run crystalline prompt system please";
        let mut root = root(json!({
            "hooks": {
                "SessionStart": [
                    { "matcher": "x", "hooks": [ { "type": "command", "command": foreign_cmd } ] }
                ]
            }
        }));
        let before = root.clone();
        assert!(
            !remove_managed_hooks(&mut root),
            "a substring command is not ours to remove"
        );
        assert_eq!(root, before, "remove leaves the substring command in place");
        // Add does not read it as already present, so our own group is appended
        // beside it.
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        let groups = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(groups.len(), 2, "ours is added beside the foreign group");
        assert_eq!(groups[0]["hooks"][0]["command"], foreign_cmd);
        assert_eq!(groups[1]["hooks"][0]["command"], cc()[0].as_str());
        // Remove drops only ours; the substring command is still there.
        assert!(remove_managed_hooks(&mut root));
        let groups = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["hooks"][0]["command"], foreign_cmd);
    }

    #[test]
    fn read_settings_reads_a_missing_file_as_empty_and_parses_an_object() {
        let dir = tempfile::tempdir().unwrap();
        // A missing file is the empty object the merge builds onto.
        let missing = dir.path().join("missing.json");
        assert!(read_settings(&missing).unwrap().is_empty());
        // A present object round-trips into its top-level map.
        let object = dir.path().join("settings.json");
        std::fs::write(&object, r#"{ "model": "opus" }"#).unwrap();
        let map = read_settings(&object).unwrap();
        assert_eq!(map["model"], "opus");
    }

    #[test]
    fn read_settings_rejects_valid_json_that_is_not_an_object() {
        // Valid JSON that is not an object (a bare array, a bare scalar) is a
        // hard error naming the path, never a silent overwrite.
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in [("array.json", "[]"), ("scalar.json", "5")] {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            let err = read_settings(&path).unwrap_err().to_string();
            assert!(
                err.contains("does not contain a JSON object"),
                "non-object JSON is rejected: {err}"
            );
            assert!(err.contains(name), "the error names the path: {err}");
        }
    }

    // --- the Copilot-owned hooks file ----------------------------------------

    #[test]
    fn add_owned_hooks_creates_the_exact_file_shape_and_is_idempotent() {
        let [copilot_start, copilot_stop] = managed_hook_commands(HarnessKind::Copilot);
        let copilot_prompt = prompt_hook_command(HarnessKind::Copilot).unwrap();
        let mut root = Map::new();
        assert!(
            add_owned_hooks(&mut root, HarnessKind::Copilot),
            "first add changes the root"
        );
        // The exact managed shape: the version marker, every PascalCase
        // event, flat command entries with Copilot's field spellings, the
        // harness flag beside the format flag and no matcher anywhere.
        assert_eq!(root["version"], 1);
        let session_start = &root["hooks"]["SessionStart"][0];
        assert_eq!(session_start["type"], "command");
        assert_eq!(session_start["command"], copilot_start.as_str());
        assert_eq!(session_start["timeoutSec"], 10);
        assert!(session_start.get("matcher").is_none());
        assert!(session_start.get("hooks").is_none(), "entries are flat");
        let stop = &root["hooks"]["Stop"][0];
        assert_eq!(stop["type"], "command");
        assert_eq!(stop["command"], copilot_stop.as_str());
        assert_eq!(stop["timeoutSec"], 10);
        // Ruled 2026-09-21: the prompt hook is written for Copilot too,
        // in the same flat shape, with its own narrower timeout - inert on
        // Copilot (its output is dropped) but present on disk regardless.
        let prompt = &root["hooks"]["UserPromptSubmit"][0];
        assert_eq!(prompt["type"], "command");
        assert_eq!(prompt["command"], copilot_prompt.as_str());
        assert_eq!(prompt["timeoutSec"], 5);
        assert!(prompt.get("matcher").is_none());
        assert!(owned_hook_present(
            &root,
            "SessionStart",
            SESSION_START_COMMAND_COPILOT
        ));
        assert!(owned_hook_present(&root, "Stop", STOP_COMMAND));
        assert!(owned_hook_present(
            &root,
            "UserPromptSubmit",
            PROMPT_COMMAND
        ));
        assert!(
            !add_owned_hooks(&mut root, HarnessKind::Copilot),
            "second add must not change the root"
        );
    }

    #[test]
    fn add_owned_hooks_keeps_a_hand_set_version_value() {
        let mut root = root(json!({ "version": 2 }));
        assert!(add_owned_hooks(&mut root, HarnessKind::Copilot));
        assert_eq!(root["version"], 2, "a present version is not fought over");
    }

    #[test]
    fn remove_owned_hooks_strips_ours_and_keeps_user_entries() {
        let mut root = Map::new();
        add_owned_hooks(&mut root, HarnessKind::Copilot);
        // A user entry inside our file, under a managed event and under an
        // event of their own.
        root["hooks"]["Stop"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "type": "command", "command": "my-own-stop" }));
        root["hooks"].as_object_mut().unwrap().insert(
            "PreToolUse".to_string(),
            json!([{ "type": "command", "command": "echo hi" }]),
        );

        assert!(remove_owned_hooks(&mut root));
        // Our emptied SessionStart is pruned; the user's data survives.
        assert!(root["hooks"].get("SessionStart").is_none());
        assert_eq!(root["hooks"]["Stop"][0]["command"], "my-own-stop");
        assert_eq!(root["hooks"]["PreToolUse"][0]["command"], "echo hi");
    }

    #[test]
    fn remove_owned_hooks_claims_a_plain_session_start_command() {
        // A hand-written plain routing command is broken in a Copilot file
        // (its text output is dropped), so removal claims it as ours.
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [ { "type": "command", "command": SESSION_START_COMMAND } ]
            }
        }));
        assert!(remove_owned_hooks(&mut root));
        assert!(root.get("hooks").is_none(), "the emptied hooks object goes");
    }

    #[test]
    fn add_owned_hooks_leaves_a_foreign_typed_hooks_value_untouched() {
        // A scalar hooks value is foreign data of an unexpected type: adding
        // the version marker still counts as a change, but the hooks value
        // itself is never coerced.
        let mut root = root(json!({ "hooks": "not an object" }));
        assert!(
            add_owned_hooks(&mut root, HarnessKind::Copilot),
            "the version marker is added"
        );
        assert_eq!(root["hooks"], "not an object");
        assert!(!owned_hook_present(&root, "Stop", STOP_COMMAND));
    }

    /// The upgrade path every existing Copilot install actually takes: the
    /// owned file already carries the right commands in the spelling an older
    /// release wrote, and both are brought up to the current one in place -
    /// one entry per event, never a second appended beside the first.
    #[test]
    fn an_older_copilot_file_is_rewritten_in_place() {
        let [copilot_start, copilot_stop] = managed_hook_commands(HarnessKind::Copilot);
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [ { "type": "command", "command": SESSION_START_COMMAND_COPILOT, "timeoutSec": 10 } ],
                "Stop": [ { "type": "command", "command": STOP_COMMAND, "timeoutSec": 10 } ]
            }
        }));
        assert!(
            add_owned_hooks(&mut root, HarnessKind::Copilot),
            "an older spelling is a change"
        );
        let session_start = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(session_start.len(), 1, "rewritten, not doubled");
        assert_eq!(session_start[0]["command"], copilot_start.as_str());
        assert_eq!(
            session_start[0]["timeoutSec"], 10,
            "the entry is repaired in place, timeout and all"
        );
        let stop = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1, "rewritten, not doubled");
        assert_eq!(stop[0]["command"], copilot_stop.as_str());
        assert!(
            !add_owned_hooks(&mut root, HarnessKind::Copilot),
            "the healed file is stable"
        );
    }

    /// Presence tolerates flags trailing the command it is asked for, but
    /// never the other way round: asking for the Copilot routing form means
    /// the Copilot routing form. A plain `crystalline prompt system` in a
    /// Copilot file produces text where an envelope is required, so it must
    /// not satisfy the requirement - and install repairs it in place rather
    /// than adding a second entry beside it.
    #[test]
    fn a_plain_routing_entry_in_a_copilot_file_is_upgraded_not_accepted() {
        let [copilot_start, _] = managed_hook_commands(HarnessKind::Copilot);
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [ { "type": "command", "command": SESSION_START_COMMAND } ]
            }
        }));
        assert!(
            !owned_hook_present(&root, "SessionStart", SESSION_START_COMMAND_COPILOT),
            "the plain command does not satisfy the envelope requirement"
        );
        assert!(
            !owned_hook_present(
                &root,
                "SessionStart",
                "crystalline prompt system --format copilot --extra"
            ),
            "nor does it satisfy a longer command it is only a prefix of"
        );
        assert!(add_owned_hooks(&mut root, HarnessKind::Copilot));
        let entries = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "repaired in place, not doubled");
        assert_eq!(entries[0]["command"], copilot_start.as_str());
        assert!(owned_hook_present(
            &root,
            "SessionStart",
            SESSION_START_COMMAND_COPILOT
        ));
    }

    /// A Copilot file holding both spellings of ours ends with one entry, not
    /// two identical ones. The plain entry produced text Copilot drops, so
    /// only the `--format copilot` entry was ever live; bringing both up to
    /// the current command would make the second one live too and inject the
    /// routing block twice per session.
    #[test]
    fn two_entries_of_ours_in_one_event_are_reduced_to_one() {
        let [copilot_start, _] = managed_hook_commands(HarnessKind::Copilot);
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [
                    { "type": "command", "command": SESSION_START_COMMAND },
                    { "type": "command", "command": SESSION_START_COMMAND_COPILOT, "timeoutSec": 10 }
                ]
            }
        }));
        assert!(add_owned_hooks(&mut root, HarnessKind::Copilot));
        let entries = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "the duplicate is dropped, not rewritten");
        assert_eq!(entries[0]["command"], copilot_start.as_str());
        assert!(
            !add_owned_hooks(&mut root, HarnessKind::Copilot),
            "the healed file is stable"
        );
    }

    /// The surviving entry keeps the dropped one's timeout.
    ///
    /// The survivor is chosen by position and takes over the dropped entry's
    /// command, so without this the real shape - a plain routing entry written
    /// first and the `--format copilot` one, with the timeout on it, written
    /// second - would leave a managed hook running on Copilot's default rather
    /// than ours, with nothing that ever puts it back.
    #[test]
    fn the_surviving_entry_inherits_the_dropped_ones_timeout() {
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [
                    { "type": "command", "command": SESSION_START_COMMAND },
                    { "type": "command", "command": SESSION_START_COMMAND_COPILOT, "timeoutSec": 7 }
                ]
            }
        }));
        assert!(add_owned_hooks(&mut root, HarnessKind::Copilot));
        let entries = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0]["timeoutSec"], 7,
            "the timeout came from the entry that was dropped, not from its position"
        );
        assert!(
            !add_owned_hooks(&mut root, HarnessKind::Copilot),
            "and the healed file is stable"
        );
    }

    /// A timeout the survivor already carries is its own, never overwritten by
    /// one from a dropped entry.
    #[test]
    fn a_timeout_on_the_survivor_is_left_alone() {
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [
                    { "type": "command", "command": SESSION_START_COMMAND, "timeoutSec": 3 },
                    { "type": "command", "command": SESSION_START_COMMAND_COPILOT, "timeoutSec": 7 }
                ]
            }
        }));
        assert!(add_owned_hooks(&mut root, HarnessKind::Copilot));
        let entries = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["timeoutSec"], 3);
    }

    /// Dropping the duplicate is a change even when the entry that survives
    /// needed no rewriting, and the file is a byte-identical no-op once it
    /// holds exactly one current entry.
    #[test]
    fn dropping_a_duplicate_entry_counts_as_a_change() {
        let [copilot_start, copilot_stop] = managed_hook_commands(HarnessKind::Copilot);
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [
                    { "type": "command", "command": copilot_start },
                    { "type": "command", "command": copilot_start }
                ],
                "Stop": [ { "type": "command", "command": copilot_stop } ]
            }
        }));
        assert!(
            add_owned_hooks(&mut root, HarnessKind::Copilot),
            "a dropped duplicate is a change even with nothing to rewrite"
        );
        assert_eq!(root["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
        assert!(
            !add_owned_hooks(&mut root, HarnessKind::Copilot),
            "and the reduced file is then a no-op"
        );
    }

    /// The reduction only ever drops a spelling we wrote. A hand-written
    /// variant beside one of ours keeps every character its author typed, and
    /// an event carrying only such a variant still gets nothing appended
    /// beside it.
    #[test]
    fn a_hand_written_owned_entry_is_never_dropped_as_a_duplicate() {
        let [copilot_start, _] = managed_hook_commands(HarnessKind::Copilot);
        let hand_written = "crystalline prompt system --workspace /repo";
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [
                    { "type": "command", "command": hand_written },
                    { "type": "command", "command": SESSION_START_COMMAND_COPILOT }
                ]
            }
        }));
        assert!(add_owned_hooks(&mut root, HarnessKind::Copilot));
        let entries = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(
            entries.len(),
            2,
            "the hand-written entry is not a duplicate"
        );
        assert_eq!(entries[0]["command"], hand_written);
        assert_eq!(entries[1]["command"], copilot_start.as_str());
    }

    /// An owned file carrying only hand-written variants of ours is counted
    /// present on all three events: nothing is appended beside them and not
    /// a character of them is rewritten.
    #[test]
    fn an_owned_file_of_hand_written_variants_alone_is_left_untouched() {
        let hand_written = "crystalline prompt system --workspace /repo";
        let hand_written_stop = "crystalline hook stop --quiet";
        let hand_written_prompt = "crystalline hook prompt --workspace /repo";
        let mut root = root(json!({
            "version": 1,
            "hooks": {
                "SessionStart": [ { "type": "command", "command": hand_written } ],
                "Stop": [ { "type": "command", "command": hand_written_stop } ],
                "UserPromptSubmit": [ { "type": "command", "command": hand_written_prompt } ]
            }
        }));
        assert!(
            !add_owned_hooks(&mut root, HarnessKind::Copilot),
            "counted present, so nothing is appended and nothing is rewritten"
        );
        let entries = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["command"], hand_written);
        assert_eq!(root["hooks"]["Stop"][0]["command"], hand_written_stop);
        assert_eq!(
            root["hooks"]["UserPromptSubmit"][0]["command"],
            hand_written_prompt
        );
    }

    /// The merged path holds the same rewrite rule and deliberately not the
    /// same cleanup: two hand-written hooks of ours in one event both ran
    /// before this rule existed, so neither is deleted, and only the first is
    /// brought up to the current spelling.
    #[test]
    fn a_second_managed_hook_in_one_event_is_left_as_its_author_wrote_it() {
        let [start, _] = cc();
        let mut root = root(json!({
            "hooks": {
                "SessionStart": [
                    { "matcher": "startup", "hooks": [ { "type": "command", "command": SESSION_START_COMMAND } ] },
                    { "matcher": "resume", "hooks": [ { "type": "command", "command": SESSION_START_COMMAND } ] }
                ]
            }
        }));
        assert!(add_managed_hooks(&mut root, HarnessKind::ClaudeCode));
        let session_start = root["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(session_start.len(), 2, "no group is deleted");
        assert_eq!(session_start[0]["hooks"][0]["command"], start.as_str());
        assert_eq!(
            session_start[1]["hooks"][0]["command"], SESSION_START_COMMAND,
            "the second is left exactly as it was found"
        );
        assert!(
            !add_managed_hooks(&mut root, HarnessKind::ClaudeCode),
            "and it is not rewritten on the next run either"
        );
    }

    // --- skill reconcile ------------------------------------------------

    use crate::receipt::{RecordedSkill, sha256_hex};
    use crate::skills_placement::{COVERED_PREFIX, SEED_PREFIX};

    /// The fake current set for reconcile tests: one skill, version 2 body.
    const CUR: &[ManagedSkill] = &[ManagedSkill {
        name: "alpha",
        content: "alpha v2 body",
        since: "0.1.0",
    }];

    /// The fake current set of a release that ships a new skill, `beta`.
    const WITH_NEW: &[ManagedSkill] = &[
        ManagedSkill {
            name: "alpha",
            content: "alpha v2 body",
            since: "0.1.0",
        },
        ManagedSkill {
            name: "beta",
            content: "beta body",
            since: "0.22.1",
        },
    ];

    fn rec(name: &str, body: &str) -> RecordedSkill {
        RecordedSkill {
            name: name.to_string(),
            sha256: sha256_hex(body.as_bytes()),
        }
    }

    fn skill_file(dir: &Path, name: &str) -> PathBuf {
        dir.join(name).join("SKILL.md")
    }

    fn bak_file(dir: &Path, name: &str) -> PathBuf {
        dir.join(name).join("SKILL.md.bak")
    }

    fn seed(dir: &Path, name: &str, body: &str) {
        let path = skill_file(dir, name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
    }

    fn status_of<'a>(report: &'a SkillsReport, name: &str) -> &'a str {
        report
            .skills
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.status)
            .unwrap_or_else(|| panic!("no report entry for {name}"))
    }

    #[test]
    fn install_mode_installs_a_missing_skill_and_records_it() {
        let dir = tempfile::tempdir().unwrap();
        let (report, records) =
            reconcile_skill_set(dir.path(), CUR, &[], &[], ReconcileMode::Install, None).unwrap();
        assert_eq!(status_of(&report, "alpha"), "installed");
        assert_eq!(
            std::fs::read_to_string(skill_file(dir.path(), "alpha")).unwrap(),
            "alpha v2 body"
        );
        assert_eq!(records, vec![rec("alpha", "alpha v2 body")]);
    }

    #[test]
    fn auto_mode_respects_a_user_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let prior = [rec("alpha", "alpha v1 body")];
        let (report, records) = reconcile_skill_set(
            dir.path(),
            CUR,
            &[],
            &prior,
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "alpha"), "user-removed");
        assert!(
            !skill_file(dir.path(), "alpha").exists(),
            "never resurrected"
        );
        assert!(records.is_empty(), "the deletion leaves the receipt too");
    }

    #[test]
    fn an_older_row_gets_a_skill_that_is_new_in_this_version() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "alpha", "alpha v2 body");
        let prior = [rec("alpha", "alpha v2 body")];
        let (report, records) = reconcile_skill_set(
            dir.path(),
            WITH_NEW,
            &[],
            &prior,
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "beta"), "installed-new");
        assert_eq!(
            std::fs::read_to_string(skill_file(dir.path(), "beta")).unwrap(),
            "beta body"
        );
        assert!(records.contains(&rec("beta", "beta body")));
    }

    #[test]
    fn a_dev_build_of_the_new_version_counts_as_older() {
        let dir = tempfile::tempdir().unwrap();
        let (report, _) = reconcile_skill_set(
            dir.path(),
            WITH_NEW,
            &[],
            &[rec("alpha", "alpha v2 body")],
            ReconcileMode::Auto,
            Some("0.22.1-dev.12"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "beta"), "installed-new");
    }

    #[test]
    fn a_row_at_the_new_version_without_the_skill_keeps_it_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (report, records) = reconcile_skill_set(
            dir.path(),
            WITH_NEW,
            &[],
            &[rec("alpha", "alpha v2 body")],
            ReconcileMode::Auto,
            Some("0.22.1"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "beta"), "user-removed");
        assert!(!skill_file(dir.path(), "beta").exists());
        assert!(!records.iter().any(|r| r.name == "beta"));
    }

    #[test]
    fn a_row_that_saw_the_skill_and_lost_it_keeps_it_removed() {
        let dir = tempfile::tempdir().unwrap();
        let prior = [rec("alpha", "alpha v2 body"), rec("beta", "beta body")];
        let (report, _) = reconcile_skill_set(
            dir.path(),
            WITH_NEW,
            &[],
            &prior,
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "beta"), "user-removed");
        assert!(!skill_file(dir.path(), "beta").exists());
    }

    #[test]
    fn an_old_row_that_lost_every_skill_gets_only_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let (report, records) = reconcile_skill_set(
            dir.path(),
            WITH_NEW,
            &[],
            &[],
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "alpha"), "user-removed");
        assert!(
            !skill_file(dir.path(), "alpha").exists(),
            "never resurrected"
        );
        assert_eq!(status_of(&report, "beta"), "installed-new");
        assert_eq!(records, vec![rec("beta", "beta body")]);
    }

    #[test]
    fn a_covered_row_never_gets_a_new_skill() {
        let dir = tempfile::tempdir().unwrap();
        for marker in [
            format!("{COVERED_PREFIX}claude-code"),
            format!("{SEED_PREFIX}alpha"),
        ] {
            let marker = RecordedSkill {
                name: marker,
                sha256: String::new(),
            };
            let (report, _) = reconcile_skill_set(
                dir.path(),
                WITH_NEW,
                &[],
                std::slice::from_ref(&marker),
                ReconcileMode::Auto,
                Some("0.22.0"),
            )
            .unwrap();
            assert_eq!(
                status_of(&report, "beta"),
                "user-removed",
                "marker {:?}",
                marker.name
            );
            assert!(!skill_file(dir.path(), "beta").exists());
        }
    }

    #[test]
    fn an_unparseable_row_version_installs_nothing_new() {
        let dir = tempfile::tempdir().unwrap();
        for v in [None, Some("garbage"), Some("")] {
            let (report, _) = reconcile_skill_set(
                dir.path(),
                WITH_NEW,
                &[],
                &[rec("alpha", "alpha v2 body")],
                ReconcileMode::Auto,
                v,
            )
            .unwrap();
            assert_eq!(
                status_of(&report, "beta"),
                "user-removed",
                "row version {v:?}"
            );
        }
    }

    #[test]
    fn an_old_clean_copy_is_updated_without_a_backup() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "alpha", "alpha v1 body");
        let prior = [rec("alpha", "alpha v1 body")];
        let (report, records) = reconcile_skill_set(
            dir.path(),
            CUR,
            &[],
            &prior,
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "alpha"), "updated");
        assert_eq!(
            std::fs::read_to_string(skill_file(dir.path(), "alpha")).unwrap(),
            "alpha v2 body"
        );
        assert!(
            !bak_file(dir.path(), "alpha").exists(),
            "clean copies need no backup"
        );
        assert_eq!(records, vec![rec("alpha", "alpha v2 body")]);
    }

    #[test]
    fn a_user_edited_copy_is_backed_up_then_updated() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "alpha", "my customized alpha");
        let prior = [rec("alpha", "alpha v1 body")];
        let (report, _) =
            reconcile_skill_set(dir.path(), CUR, &[], &prior, ReconcileMode::Install, None)
                .unwrap();
        assert_eq!(status_of(&report, "alpha"), "updated-backup");
        assert_eq!(
            std::fs::read_to_string(skill_file(dir.path(), "alpha")).unwrap(),
            "alpha v2 body"
        );
        assert_eq!(
            std::fs::read_to_string(bak_file(dir.path(), "alpha")).unwrap(),
            "my customized alpha"
        );
    }

    #[test]
    fn a_mismatch_without_any_receipt_is_backed_up_too() {
        // No receipt at all: overwrite-with-backup is the safe fallback.
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "alpha", "who knows what this is");
        let (report, _) = reconcile_skill_set(
            dir.path(),
            CUR,
            &[],
            &[],
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "alpha"), "updated-backup");
        assert_eq!(
            std::fs::read_to_string(bak_file(dir.path(), "alpha")).unwrap(),
            "who knows what this is"
        );
    }

    #[test]
    fn a_backup_overwrites_an_earlier_backup() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "alpha", "second edit");
        std::fs::write(bak_file(dir.path(), "alpha"), "first edit").unwrap();
        let (_, _) = reconcile_skill_set(
            dir.path(),
            CUR,
            &[],
            &[],
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(bak_file(dir.path(), "alpha")).unwrap(),
            "second edit",
            "the newest divergence wins"
        );
    }

    #[test]
    fn a_receipt_retired_clean_skill_is_removed_with_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "beta", "beta v1 body");
        let prior = [rec("beta", "beta v1 body")];
        let (report, records) = reconcile_skill_set(
            dir.path(),
            CUR,
            &[],
            &prior,
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "beta"), "removed-retired");
        assert!(
            !dir.path().join("beta").exists(),
            "the emptied folder is pruned"
        );
        assert!(records.iter().all(|r| r.name != "beta"));
    }

    #[test]
    fn a_receipt_retired_edited_skill_is_renamed_to_bak() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "beta", "my customized beta");
        let prior = [rec("beta", "beta v1 body")];
        let (report, _) = reconcile_skill_set(
            dir.path(),
            CUR,
            &[],
            &prior,
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "beta"), "retired-backup");
        assert!(
            !skill_file(dir.path(), "beta").exists(),
            "the live skill is gone"
        );
        assert_eq!(
            std::fs::read_to_string(bak_file(dir.path(), "beta")).unwrap(),
            "my customized beta"
        );
    }

    #[test]
    fn a_list_retired_skill_without_a_receipt_is_renamed_to_bak() {
        // Only the static retired list knows this name; without a hash the
        // copy cannot be proven ours, so it is preserved as the backup.
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "gamma", "gamma body");
        let (report, _) = reconcile_skill_set(
            dir.path(),
            CUR,
            &["gamma"],
            &[],
            ReconcileMode::Install,
            None,
        )
        .unwrap();
        assert_eq!(status_of(&report, "gamma"), "retired-backup");
        assert_eq!(
            std::fs::read_to_string(bak_file(dir.path(), "gamma")).unwrap(),
            "gamma body"
        );
    }

    #[test]
    fn a_list_retired_skill_with_a_receipt_hash_is_removed_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "gamma", "gamma body");
        let prior = [rec("gamma", "gamma body")];
        let (report, _) = reconcile_skill_set(
            dir.path(),
            CUR,
            &["gamma"],
            &prior,
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "gamma"), "removed-retired");
        assert!(!dir.path().join("gamma").exists());
    }

    #[test]
    fn an_absent_retired_skill_reports_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let prior = [rec("beta", "beta v1 body")];
        let (report, _) = reconcile_skill_set(
            dir.path(),
            CUR,
            &["gamma"],
            &prior,
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert!(
            report
                .skills
                .iter()
                .all(|s| s.name != "beta" && s.name != "gamma")
        );
    }

    #[test]
    fn an_already_current_skill_refreshes_its_record_untouched() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), "alpha", "alpha v2 body");
        let (report, records) = reconcile_skill_set(
            dir.path(),
            CUR,
            &[],
            &[],
            ReconcileMode::Auto,
            Some("0.22.0"),
        )
        .unwrap();
        assert_eq!(status_of(&report, "alpha"), "already-current");
        assert_eq!(records, vec![rec("alpha", "alpha v2 body")]);
    }

    // --- hostile receipt names: the path-escape guard -----------------------
    //
    // The receipt is attacker-writable local state. `is_plain_skill_name` is
    // what stands between a hostile recorded name and `dir.join(name)`; these
    // lock its classification in directly, then prove it end to end against
    // the two loops that consume receipt names.

    #[test]
    fn is_plain_skill_name_rejects_every_hostile_shape() {
        // "C:evil" and "C:.." are the Windows drive-relative forms: no
        // separator at all, but the drive prefix makes `Path::join` replace
        // the base there. The classification is a pure string check, so it
        // asserts the same on every platform.
        for hostile in ["/tmp/evil", "../escape", "a/b", "..", "", "C:evil", "C:.."] {
            assert!(
                !is_plain_skill_name(hostile),
                "{hostile:?} must not be usable as a path component"
            );
        }
        assert!(is_plain_skill_name("crystalline-routing"));
    }

    #[test]
    fn reconcile_skips_hostile_receipt_names_leaving_them_untouched() {
        let work = tempfile::tempdir().unwrap();
        let dir = work.path().join("skills");
        std::fs::create_dir_all(&dir).unwrap();

        // Canaries at the exact locations a missing guard would have
        // followed: an absolute path elsewhere in the sandbox, and the
        // sibling directory "../escape" resolves to, one level above `dir`.
        // Both carry a body whose hash matches the hostile record, so an
        // unguarded `retire` would recognize them as "ours" and delete them.
        let absolute_target = work.path().join("elsewhere");
        std::fs::create_dir_all(&absolute_target).unwrap();
        std::fs::write(absolute_target.join("SKILL.md"), "absolute canary").unwrap();
        let escape_target = work.path().join("escape");
        std::fs::create_dir_all(&escape_target).unwrap();
        std::fs::write(escape_target.join("SKILL.md"), "escape canary").unwrap();
        let nested_target = dir.join("a").join("b");

        seed(&dir, "alpha", "alpha v1 body");
        let absolute_name = absolute_target.to_str().unwrap().to_string();
        let prior = vec![
            rec(&absolute_name, "absolute canary"),
            rec("../escape", "escape canary"),
            rec("a/b", "hostile"),
            rec("..", "hostile"),
            rec("", "hostile"),
            rec("alpha", "alpha v1 body"),
        ];
        let (report, _records) =
            reconcile_skill_set(&dir, CUR, &[], &prior, ReconcileMode::Auto, Some("0.22.0"))
                .unwrap();

        // The plain sibling name still reconciles normally.
        assert_eq!(status_of(&report, "alpha"), "updated");
        // None of the hostile names produced a report entry.
        for hostile in [absolute_name.as_str(), "../escape", "a/b", "..", ""] {
            assert!(
                report.skills.iter().all(|s| s.name != hostile),
                "{hostile:?} must not appear in the report"
            );
        }
        // No filesystem effect outside the tempdir's own skill folder.
        assert_eq!(
            std::fs::read_to_string(absolute_target.join("SKILL.md")).unwrap(),
            "absolute canary",
            "the absolute name was never followed"
        );
        assert_eq!(
            std::fs::read_to_string(escape_target.join("SKILL.md")).unwrap(),
            "escape canary",
            "the relative escape was never followed"
        );
        assert!(!nested_target.exists(), "the nested name was never created");
    }

    #[test]
    fn uninstall_skips_hostile_receipt_names_leaving_them_untouched() {
        let work = tempfile::tempdir().unwrap();
        let dir = work.path().join("skills");
        std::fs::create_dir_all(&dir).unwrap();

        // A plain leftover the receipt legitimately remembers, to prove the
        // guard does not disturb an ordinary name.
        seed(&dir, "beta", "beta body");
        // A canary at the location a missing guard would have deleted.
        let escape_target = work.path().join("escape");
        std::fs::create_dir_all(&escape_target).unwrap();
        std::fs::write(escape_target.join("SKILL.md"), "escape canary").unwrap();

        let prior = vec![
            rec("beta", "beta body"),
            rec("/tmp/evil", "hostile"),
            rec("../escape", "escape canary"),
            rec("a/b", "hostile"),
            rec("..", "hostile"),
            rec("", "hostile"),
        ];
        let report = uninstall_skills(&dir, &prior, false).unwrap();

        // The plain sibling name still reconciles normally.
        assert_eq!(status_of(&report, "beta"), "removed");
        assert!(!dir.join("beta").exists());
        // None of the hostile names produced a report entry.
        for hostile in ["/tmp/evil", "../escape", "a/b", "..", ""] {
            assert!(
                report.skills.iter().all(|s| s.name != hostile),
                "{hostile:?} must not appear in the report"
            );
        }
        // No filesystem effect outside the tempdir's own skill folder.
        assert_eq!(
            std::fs::read_to_string(escape_target.join("SKILL.md")).unwrap(),
            "escape canary",
            "the relative escape was never followed"
        );
    }

    // --- shared skills folders --------------------------------------------

    fn user_row(harness: &str, skills: Vec<RecordedSkill>) -> receipt::InstallRecord {
        receipt::InstallRecord {
            harness: harness.to_string(),
            scope: "user".to_string(),
            project_path: None,
            version: "0.22.1".to_string(),
            parts: receipt::Parts {
                mcp: true,
                hooks: true,
                skills: true,
            },
            skills,
            ..Default::default()
        }
    }

    fn managed_records() -> Vec<RecordedSkill> {
        managed_skills()
            .iter()
            .map(|&(name, body)| rec(name, body))
            .collect()
    }

    fn seed_managed(dir: &Path) {
        for &(name, body) in managed_skills().iter() {
            seed(dir, name, body);
        }
    }

    /// The reference count on uninstall: Codex and Cursor both write
    /// `~/.agents/skills`, so uninstalling one of them leaves every file the
    /// other still needs; once it is the last writer, the clean copies go.
    #[test]
    fn uninstall_keeps_a_skills_folder_another_row_still_writes() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let dir = home.join(".agents/skills");
        seed_managed(&dir);

        let mut book = receipt::Receipt::default();
        book.upsert(user_row("codex", managed_records()));
        book.upsert(user_row("cursor", managed_records()));
        let report = skills_to_remove(
            HarnessKind::Codex,
            true,
            &dir,
            &managed_records(),
            false,
            &book,
            &f,
        )
        .unwrap();
        for &(name, _) in managed_skills().iter() {
            assert!(skill_file(&dir, name).is_file(), "{name} stays for Cursor");
            assert_eq!(status_of(&report, name), "kept-shared");
        }

        book.remove("codex", "user", None);
        let report = skills_to_remove(
            HarnessKind::Cursor,
            true,
            &dir,
            &managed_records(),
            false,
            &book,
            &f,
        )
        .unwrap();
        for &(name, _) in managed_skills().iter() {
            assert!(
                !skill_file(&dir, name).exists(),
                "{name} goes with the last writer"
            );
            assert_eq!(status_of(&report, name), "removed");
        }
    }

    /// A covered row wrote nothing, so its uninstall removes nothing, even
    /// clean copies another harness's receipt row may have lost track of.
    #[test]
    fn uninstalling_a_covered_row_removes_nothing() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let dir = home.join(".agents/skills");
        seed_managed(&dir);
        let marker = vec![RecordedSkill {
            name: format!("{}claude-code", crate::skills_placement::COVERED_PREFIX),
            sha256: String::new(),
        }];
        let mut book = receipt::Receipt::default();
        book.upsert(user_row("cursor", marker.clone()));
        skills_to_remove(HarnessKind::Cursor, true, &dir, &marker, false, &book, &f).unwrap();
        for &(name, _) in managed_skills().iter() {
            assert!(skill_file(&dir, name).is_file(), "{name}");
        }
    }

    /// A project-scope uninstall is never reference counted: project folders
    /// are the row's own, even when run from the home folder.
    #[test]
    fn a_project_uninstall_ignores_the_user_rows() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let dir = home.join(".agents/skills");
        seed_managed(&dir);
        let mut book = receipt::Receipt::default();
        book.upsert(user_row("cursor", managed_records()));
        skills_to_remove(
            HarnessKind::Codex,
            false,
            &dir,
            &managed_records(),
            false,
            &book,
            &f,
        )
        .unwrap();
        for &(name, _) in managed_skills().iter() {
            assert!(!skill_file(&dir, name).exists(), "{name}");
        }
    }

    /// The session-start refresh keeps a covered row's marker: Auto mode on
    /// the marker alone would see every skill missing, record an empty list
    /// and so lose the hand-over for good.
    #[test]
    fn the_session_start_refresh_keeps_a_covered_rows_marker() {
        let work = tempfile::tempdir().unwrap();
        let paths = HarnessPaths {
            settings: work.path().join("hooks.json"),
            skills_dir: work.path().join("skills"),
        };
        let marker = RecordedSkill {
            name: format!("{}claude-code", crate::skills_placement::COVERED_PREFIX),
            sha256: String::new(),
        };
        let mut entry = user_row("cursor", vec![marker.clone()]);
        entry.parts.hooks = false;
        reconcile_entry(HarnessKind::Cursor, &mut entry, &paths).unwrap();
        assert_eq!(entry.skills, vec![marker]);
        assert!(!paths.skills_dir.exists(), "nothing written");
    }

    /// A row on MCP has no skill files: the session-start refresh after a
    /// version change must not write them back, not even a skill new in
    /// this release.
    #[test]
    fn the_session_refresh_skips_skills_for_an_mcp_row() {
        let work = tempfile::tempdir().unwrap();
        let paths = HarnessPaths {
            settings: work.path().join("settings.json"),
            skills_dir: work.path().join("skills"),
        };
        let mut entry = user_row("claude-code", Vec::new());
        entry.version = "0.1.0".to_string();
        entry.parts.hooks = false;
        entry.skills_delivery = Some(crystalline_core::SkillDelivery::Mcp);
        reconcile_entry(HarnessKind::ClaudeCode, &mut entry, &paths).unwrap();
        assert!(entry.skills.is_empty());
        assert!(!paths.skills_dir.exists(), "nothing written");

        // The same row on files gets the skills new since 0.1.0.
        entry.skills_delivery = None;
        reconcile_entry(HarnessKind::ClaudeCode, &mut entry, &paths).unwrap();
        assert!(!entry.skills.is_empty());
    }

    fn marker_of(by: &str) -> RecordedSkill {
        RecordedSkill {
            name: format!("{}{by}", crate::skills_placement::COVERED_PREFIX),
            sha256: String::new(),
        }
    }

    /// The rebalance applied: Cursor installed first wrote `~/.agents/skills`;
    /// once Claude Code writes `~/.claude/skills`, which Cursor reads too,
    /// Cursor's clean copies go, an edited one stays with a notice, and the
    /// row records the marker. Uninstalling Claude Code hands the skills back,
    /// and the edited copy is still the person's: left alone, unrecorded, no
    /// backup file.
    #[test]
    fn the_rebalance_covers_and_hands_over_on_disk() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let agents = home.join(".agents/skills");
        seed_managed(&agents);
        let edited = managed_skills()[0].0;
        seed(&agents, edited, "my own words");

        let mut book = receipt::Receipt::default();
        book.upsert(user_row("cursor", managed_records()));
        book.upsert(user_row("claude-code", managed_records()));
        let (changed, notices) = crate::skills_placement::rebalance(&mut book, &f, None);
        assert!(changed);
        let cursor = book.find("cursor", "user", None).unwrap();
        assert_eq!(cursor.skills.len(), 1);
        assert_eq!(
            crate::skills_placement::covered_by(&cursor.skills[0]),
            Some(HarnessKind::ClaudeCode)
        );
        for &(name, _) in managed_skills().iter() {
            assert_eq!(
                skill_file(&agents, name).is_file(),
                name == edited,
                "{name}"
            );
        }
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].starts_with(&format!(
                "kept {edited} in {}: it was edited;",
                agents.display()
            )),
            "{notices:?}"
        );

        let departed = book.find("claude-code", "user", None).cloned().unwrap();
        book.remove("claude-code", "user", None);
        let (changed, notices) = crate::skills_placement::rebalance(&mut book, &f, Some(&departed));
        assert!(changed);
        assert_eq!(
            notices,
            vec![format!(
                "kept {edited} in {}: it was edited",
                agents.display()
            )]
        );
        let cursor = book.find("cursor", "user", None).unwrap();
        assert_eq!(cursor.skills.len(), managed_skills().len() - 1);
        assert!(cursor.skills.iter().all(|s| s.name != edited));
        for &(name, body) in managed_skills().iter() {
            let expected = if name == edited { "my own words" } else { body };
            assert_eq!(
                std::fs::read_to_string(skill_file(&agents, name)).unwrap(),
                expected,
                "{name}"
            );
            assert!(
                !skill_file(&agents, name)
                    .with_file_name("SKILL.md.bak")
                    .exists(),
                "a hand-over never writes a backup: {name}"
            );
        }
        assert!(
            !crate::skills_placement::rebalance(&mut book, &f, None).0,
            "settled"
        );
    }

    /// Ruling R1: a hand-over writes only the skills the cover still listed,
    /// so one the person removed under Claude Code does not come back in
    /// Cursor. Ruling R3: a file the cover's hash proves an old clean copy
    /// is updated in place, without a backup.
    #[test]
    fn a_hand_over_writes_only_the_skills_the_cover_still_listed() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let agents = home.join(".agents/skills");
        let managed = managed_skills();
        let removed = managed[0].0;
        let stale = managed[1].0;
        let old_body = "an older release's body";
        seed(&agents, stale, old_body);

        let mut cover: Vec<RecordedSkill> = managed_records()
            .into_iter()
            .filter(|r| r.name != removed)
            .collect();
        for r in &mut cover {
            if r.name == stale {
                *r = rec(stale, old_body);
            }
        }
        let departed = user_row("claude-code", cover);
        let mut book = receipt::Receipt::default();
        book.upsert(user_row("cursor", vec![marker_of("claude-code")]));
        let (changed, notices) = crate::skills_placement::rebalance(&mut book, &f, Some(&departed));
        assert!(changed);
        assert!(notices.is_empty(), "{notices:?}");
        assert!(
            !skill_file(&agents, removed).exists(),
            "removed stays removed"
        );
        let cursor = book.find("cursor", "user", None).unwrap();
        assert_eq!(cursor.skills.len(), managed.len() - 1);
        assert!(cursor.skills.iter().all(|s| s.name != removed));
        for &(name, body) in managed.iter().filter(|&&(n, _)| n != removed) {
            assert_eq!(
                std::fs::read_to_string(skill_file(&agents, name)).unwrap(),
                body,
                "{name}"
            );
        }
        assert!(
            !skill_file(&agents, stale)
                .with_file_name("SKILL.md.bak")
                .exists()
        );
    }

    /// Ruling R1: when the cover's list was empty (the person removed every
    /// skill), the hand-over writes nothing and records an empty list, never
    /// the marker, so nothing is handed over again later.
    #[test]
    fn a_hand_over_from_an_emptied_cover_writes_nothing() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let departed = user_row("claude-code", Vec::new());
        let mut book = receipt::Receipt::default();
        book.upsert(user_row("cursor", vec![marker_of("claude-code")]));
        let (changed, _) = crate::skills_placement::rebalance(&mut book, &f, Some(&departed));
        assert!(changed);
        assert!(book.find("cursor", "user", None).unwrap().skills.is_empty());
        assert!(!home.join(".agents/skills").exists());
        assert!(!crate::skills_placement::rebalance(&mut book, &f, None).0);
    }

    /// Ruling R2: a Claude Code row whose list Auto mode emptied still covers
    /// Cursor; the session-start rebalance hands nothing over.
    #[test]
    fn an_emptied_cover_keeps_covering() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let mut book = receipt::Receipt::default();
        book.upsert(user_row("claude-code", Vec::new()));
        book.upsert(user_row("cursor", vec![marker_of("claude-code")]));
        assert!(!crate::skills_placement::rebalance(&mut book, &f, None).0);
        assert!(!home.join(".agents/skills").exists());
        assert_eq!(
            book.find("cursor", "user", None).unwrap().skills,
            vec![marker_of("claude-code")]
        );
    }

    /// A hand-over into a folder Codex still writes: a skill the person
    /// removed there (missing from Codex's row) is not written again, and
    /// Codex's edited copy is left alone with a notice and no backup.
    #[test]
    fn a_hand_over_into_a_shared_folder_respects_the_co_writer() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let agents = home.join(".agents/skills");
        let managed = managed_skills();
        let removed = managed[0].0;
        let edited = managed[1].0;
        seed_managed(&agents);
        std::fs::remove_dir_all(agents.join(removed)).unwrap();
        seed(&agents, edited, "codex user's words");

        let mut book = receipt::Receipt::default();
        book.upsert(user_row(
            "codex",
            managed_records()
                .into_iter()
                .filter(|r| r.name != removed)
                .collect(),
        ));
        book.upsert(user_row("cursor", vec![marker_of("claude-code")]));
        let departed = user_row("claude-code", managed_records());
        let (changed, notices) = crate::skills_placement::rebalance(&mut book, &f, Some(&departed));
        assert!(changed);
        assert!(!skill_file(&agents, removed).exists(), "not resurrected");
        assert_eq!(
            std::fs::read_to_string(skill_file(&agents, edited)).unwrap(),
            "codex user's words"
        );
        assert!(
            !skill_file(&agents, edited)
                .with_file_name("SKILL.md.bak")
                .exists()
        );
        assert_eq!(
            notices,
            vec![format!(
                "kept {edited} in {}: it was edited",
                agents.display()
            )]
        );
        let cursor = book.find("cursor", "user", None).unwrap();
        assert_eq!(cursor.skills.len(), managed.len() - 2);
    }

    /// Re-review probe D: Codex's list is empty because the person removed
    /// every skill from `~/.agents/skills`. Codex still shares that folder,
    /// so a hand-over into it writes nothing back.
    #[test]
    fn a_hand_over_into_a_folder_an_emptied_co_writer_shares_writes_nothing() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let agents = home.join(".agents/skills");
        for co_writer in ["codex", "gemini"] {
            let mut book = receipt::Receipt::default();
            book.upsert(user_row(co_writer, Vec::new()));
            book.upsert(user_row("cursor", vec![marker_of("claude-code")]));
            let departed = user_row("claude-code", managed_records());
            let (changed, _) = crate::skills_placement::rebalance(&mut book, &f, Some(&departed));
            assert!(changed, "{co_writer}");
            assert!(!agents.exists(), "{co_writer}: nothing written back");
            assert!(
                book.find("cursor", "user", None).unwrap().skills.is_empty(),
                "{co_writer}"
            );
        }
    }

    /// Re-review N1: a hand-over that fails keeps the departed cover's list
    /// in the row, so the session-start retry writes only those skills and
    /// never falls back to the full set.
    #[test]
    fn a_failed_hand_over_keeps_the_cover_list_for_the_retry() {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let copilot = home.join(".copilot");
        let roots = crate::skills_placement::test_roots(&home, &copilot);
        let f = crate::skills_placement::Folders { roots: &roots };
        let managed = managed_skills();
        let removed = managed[0].0;
        // A file where the ~/.agents folder belongs makes every write fail.
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".agents"), "in the way").unwrap();

        let departed = user_row(
            "claude-code",
            managed_records()
                .into_iter()
                .filter(|r| r.name != removed)
                .collect(),
        );
        let mut book = receipt::Receipt::default();
        book.upsert(user_row("cursor", vec![marker_of("claude-code")]));
        let (_, notices) = crate::skills_placement::rebalance(&mut book, &f, Some(&departed));
        assert!(
            notices.iter().any(|n| n.starts_with("Could not write")),
            "{notices:?}"
        );
        let cursor = book.find("cursor", "user", None).unwrap().clone();
        assert!(crate::skills_placement::is_covered(&cursor), "{cursor:?}");

        // The next session start: no departed row, no Claude Code row.
        std::fs::remove_file(home.join(".agents")).unwrap();
        let (changed, notices) = crate::skills_placement::rebalance(&mut book, &f, None);
        assert!(changed, "{notices:?}");
        let agents = home.join(".agents/skills");
        assert!(
            !skill_file(&agents, removed).exists(),
            "removed stays removed"
        );
        let cursor = book.find("cursor", "user", None).unwrap();
        assert_eq!(cursor.skills.len(), managed.len() - 1, "{cursor:?}");
        for &(name, body) in managed.iter().filter(|&&(n, _)| n != removed) {
            assert_eq!(
                std::fs::read_to_string(skill_file(&agents, name)).unwrap(),
                body
            );
        }
    }
}

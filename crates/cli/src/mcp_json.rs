//! The MCP entry in a harness JSON file: what install writes, how an
//! existing entry is read back, and the edits for install and uninstall.
//! Pure functions; the caller reads and writes the file.

use std::path::Path;

use crystalline_core::harness::HarnessKind;
use crystalline_core::jsonc_edit::{Edit, JsonIn, Prune, SegBuf};
use crystalline_core::{EntryShape, McpStyle};
use serde_json::Value;

use crate::harness_command::is_crystalline_program;

/// The entry's own key.
const ENTRY_KEY: &str = "crystalline";

/// What a harness's profile row says about its MCP entry. The functions
/// here take this, or a [`HarnessKind`] that stands for its row, and never
/// ask which harness it is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EntryRow {
    /// The keys that lead from the top of the file to the server map.
    pub(crate) keys: &'static [&'static str],
    /// How the entry is spelled.
    pub(crate) shape: EntryShape,
    /// The harness id the entry passes to `--harness`.
    pub(crate) id: &'static str,
}

impl From<HarnessKind> for EntryRow {
    fn from(harness: HarnessKind) -> EntryRow {
        let (keys, shape) = match harness.profile().mcp {
            McpStyle::JsonEntry { keys, shape, .. } => (keys, shape),
            // Such a harness has no file to edit. What a person would add
            // by hand is the plain entry.
            McpStyle::Legacy | McpStyle::Cli { .. } => {
                (["mcpServers"].as_slice(), EntryShape::Plain)
            }
        };
        EntryRow {
            keys,
            shape,
            id: harness.id(),
        }
    }
}

impl EntryRow {
    /// The path of the entry in the file.
    fn path(&self) -> Vec<SegBuf> {
        self.keys
            .iter()
            .copied()
            .chain([ENTRY_KEY])
            .map(|key| SegBuf::Key(key.to_string()))
            .collect()
    }
}

/// What an existing `crystalline` entry in the server map is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryState {
    /// No entry.
    Missing,
    /// Our entry as install writes it today (harness defaults beside it
    /// are allowed).
    UpToDate,
    /// Our entry in an older shape (no `--harness`, another harness id, or
    /// bare where an absolute path is wanted): install rewrites it.
    Ours,
    /// Anything else: left alone unless uninstall is forced.
    Customised,
}

fn s(text: &str) -> JsonIn {
    JsonIn::Str(text.to_string())
}

/// The minimal local entry for a harness (spec 3.3). `env`, `disabled`,
/// `autoApprove`, `timeout` and `trust` are left out.
pub(crate) fn desired_entry(row: impl Into<EntryRow>, program: &str) -> JsonIn {
    let row = row.into();
    let args = [s("mcp"), s("--harness"), s(row.id)];
    let mut members = Vec::new();
    let mut add = |key: &str, value| members.push((key.to_string(), value));
    match row.shape {
        EntryShape::CursorStdio => {
            add("type", s("stdio"));
            add("command", s(program));
            add("args", JsonIn::Array(args.into()));
        }
        EntryShape::Plain => {
            add("command", s(program));
            add("args", JsonIn::Array(args.into()));
        }
        EntryShape::CommandArray => {
            add("type", s("local"));
            let words = [s(program)].into_iter().chain(args).collect();
            add("command", JsonIn::Array(words));
        }
    }
    JsonIn::Object(members)
}

/// How an existing entry starts its server.
struct Spelled<'a> {
    program: &'a str,
    /// `None` when they are missing or not all strings.
    args: Option<Vec<&'a str>>,
}

/// Read the program and its arguments from an entry in the row's shape;
/// `None` when it names no program there.
fn spelled(shape: EntryShape, entry: &Value) -> Option<Spelled<'_>> {
    let command = entry.get("command")?;
    match shape {
        EntryShape::CursorStdio | EntryShape::Plain => Some(Spelled {
            program: command.as_str()?,
            args: entry
                .get("args")
                .and_then(Value::as_array)
                .and_then(|args| all_strings(args)),
        }),
        EntryShape::CommandArray => {
            let (program, args) = command.as_array()?.split_first()?;
            Some(Spelled {
                program: program.as_str()?,
                args: all_strings(args),
            })
        }
    }
}

fn all_strings(values: &[Value]) -> Option<Vec<&str>> {
    values.iter().map(Value::as_str).collect()
}

/// The program our entry in `root` starts, when it is a crystalline one.
pub(crate) fn stored_program(row: impl Into<EntryRow>, root: &Value) -> Option<String> {
    let row = row.into();
    let entry = existing_entry(row, Some(root)).ok()??;
    spelled(row.shape, entry)
        .map(|found| found.program)
        .filter(|program| is_crystalline_program(program))
        .map(str::to_string)
}

/// Whether `root` has an entry named `crystalline` in the row's server map,
/// ours or not.
pub(crate) fn holds_entry(row: impl Into<EntryRow>, root: &Value) -> bool {
    matches!(existing_entry(row.into(), Some(root)), Ok(Some(_)))
}

/// Whether a key beside the command leaves the entry ours: the shape's own
/// `type`, or a value the harness fills in by default (spec decision 9). No
/// harness fills in anything beside a command array, so there every other
/// key is the person's.
fn is_expected(shape: EntryShape, key: &str, value: &Value) -> bool {
    if shape == EntryShape::CommandArray {
        return key == "type" && value.as_str() == Some("local");
    }
    match key {
        "args" => true,
        "type" => value.as_str() == Some("stdio"),
        "env" => value.as_object().is_some_and(|o| o.is_empty()),
        "disabled" | "trust" => value == &Value::Bool(false),
        "autoApprove" => value.as_array().is_some_and(|a| a.is_empty()),
        _ => false,
    }
}

/// Read an existing entry back. The command spelling is not judged here
/// (see [`plan_mcp_install`]); a crystalline program in either spelling
/// counts.
pub(crate) fn classify(row: impl Into<EntryRow>, entry: &Value) -> EntryState {
    let row = row.into();
    let Some(map) = entry.as_object() else {
        return EntryState::Customised;
    };
    let Some(Spelled {
        program,
        args: Some(args),
    }) = spelled(row.shape, entry)
    else {
        return EntryState::Customised;
    };
    let ours = is_crystalline_program(program)
        && map
            .iter()
            .all(|(key, value)| key == "command" || is_expected(row.shape, key, value));
    if !ours {
        return EntryState::Customised;
    }
    match args.as_slice() {
        ["mcp"] => EntryState::Ours,
        // A command array counts only as a `"type": "local"` entry, so one
        // that lost its type is written again.
        ["mcp", "--harness", id] if *id == row.id => {
            if row.shape == EntryShape::CommandArray && !map.contains_key("type") {
                EntryState::Ours
            } else {
                EntryState::UpToDate
            }
        }
        ["mcp", "--harness", id] if HarnessKind::ALL.iter().any(|k| k.id() == *id) => {
            EntryState::Ours
        }
        _ => EntryState::Customised,
    }
}

/// The existing entry in the row's server map, or the sentence the report
/// prints when the file's shape does not allow one.
fn existing_entry(row: EntryRow, root: Option<&Value>) -> Result<Option<&Value>, String> {
    let Some(root) = root else {
        return Ok(None);
    };
    let Some(mut map) = root.as_object() else {
        return Err("the file does not hold a JSON object at the top level. Make it an object ({}) and run the command again".to_string());
    };
    for (depth, key) in row.keys.iter().enumerate() {
        map = match map.get(*key) {
            None => return Ok(None),
            Some(Value::Object(inner)) => inner,
            Some(_) => {
                return Err(format!(
                    "\"{}\" is not a JSON object. Make it an object ({{}}) or remove it and run the command again",
                    row.keys[..=depth].join(".")
                ));
            }
        };
    }
    Ok(map.get(ENTRY_KEY))
}

/// The state of the entry and the edits install makes. `root` is `None`
/// for a file that does not exist.
pub(crate) fn plan_mcp_install(
    row: impl Into<EntryRow>,
    root: Option<&Value>,
    program: &str,
) -> Result<(EntryState, Vec<Edit>), String> {
    let row = row.into();
    let set = || Edit::Set {
        path: row.path(),
        value: desired_entry(row, program),
    };
    let Some(entry) = existing_entry(row, root)? else {
        return Ok((EntryState::Missing, vec![set()]));
    };
    let mut state = classify(row, entry);
    // A command that is not the wanted program is rewritten: bare where an
    // absolute path is wanted, or another path (maybe dead or old). An
    // explicit install passes the crystalline on PATH, so a stale path is
    // replaced.
    if state == EntryState::UpToDate
        && spelled(row.shape, entry).is_none_or(|found| found.program != program)
    {
        state = EntryState::Ours;
    }
    let edits = if state == EntryState::Ours {
        vec![set()]
    } else {
        Vec::new()
    };
    Ok((state, edits))
}

/// The state of the entry and the edits uninstall makes: a removal that
/// also drops every map above the entry that this left empty.
pub(crate) fn plan_mcp_uninstall(
    row: impl Into<EntryRow>,
    root: &Value,
    force: bool,
) -> Result<(EntryState, Vec<Edit>), String> {
    let row = row.into();
    let Some(entry) = existing_entry(row, Some(root))? else {
        return Ok((EntryState::Missing, Vec::new()));
    };
    let state = classify(row, entry);
    let remove = state != EntryState::Customised || force;
    let edits = if remove {
        vec![Edit::Remove {
            path: row.path(),
            prune: Prune::Emptied,
        }]
    } else {
        Vec::new()
    };
    Ok((state, edits))
}

/// The report status for an install that found this state.
pub(crate) fn install_status(state: EntryState) -> &'static str {
    match state {
        EntryState::Missing => "registered",
        EntryState::Ours => "repaired",
        EntryState::UpToDate => "already-present",
        EntryState::Customised => "already-present-customised",
    }
}

/// The report status for an uninstall that found this state.
pub(crate) fn uninstall_status(state: EntryState, force: bool) -> &'static str {
    match state {
        EntryState::Missing => "not-present",
        EntryState::UpToDate | EntryState::Ours => "removed",
        EntryState::Customised if force => "removed-forced",
        EntryState::Customised => "kept-customised",
    }
}

/// What the report prints when the file could not be edited or holds a
/// customised entry: the entry itself, for the person to add by hand.
pub(crate) fn manual_hint(row: impl Into<EntryRow>, program: &str, path: &Path) -> String {
    let row = row.into();
    let json =
        serde_json::to_string_pretty(&desired_entry(row, program).to_value()).unwrap_or_default();
    format!(
        "Add this under {} in {}: {json}",
        row.keys.join("."),
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness_command::{TEST_OTHER_PROGRAM, TEST_PROGRAM};
    use crystalline_core::jsonc_edit::{apply_edits, parse_value};
    const CURSOR_MCP: &str = include_str!("../../core/tests/fixtures/harness/cursor-mcp.json");
    const KIRO_MCP: &str = include_str!("../../core/tests/fixtures/harness/kiro-mcp.json");

    #[test]
    fn each_harness_gets_its_documented_minimal_entry() {
        assert_eq!(
            desired_entry(HarnessKind::OpenCode, "crystalline").to_value(),
            serde_json::json!({"type": "local", "command": ["crystalline", "mcp", "--harness", "opencode"]})
        );
        assert_eq!(
            desired_entry(HarnessKind::Cursor, TEST_PROGRAM).to_value(),
            serde_json::json!({"type": "stdio", "command": TEST_PROGRAM, "args": ["mcp", "--harness", "cursor"]})
        );
        for (k, id) in [
            (HarnessKind::Kiro, "kiro"),
            (HarnessKind::Gemini, "gemini"),
            (HarnessKind::Qwen, "qwen"),
        ] {
            assert_eq!(
                desired_entry(k, "crystalline").to_value(),
                serde_json::json!({"command": "crystalline", "args": ["mcp", "--harness", id]})
            );
        }
    }

    #[test]
    fn harness_defaults_beside_our_entry_still_read_as_ours() {
        let e = serde_json::json!({"command": TEST_PROGRAM, "args": ["mcp", "--harness", "kiro"], "env": {}, "disabled": false, "autoApprove": []});
        assert_eq!(classify(HarnessKind::Kiro, &e), EntryState::UpToDate);
        for customised in [
            serde_json::json!({"command": TEST_PROGRAM, "args": ["mcp", "--harness", "kiro"], "env": {"RUST_LOG": "debug"}}),
            serde_json::json!({"command": TEST_PROGRAM, "args": ["mcp", "--harness", "kiro", "--db", "/tmp/x"]}),
            serde_json::json!({"url": "https://team.example/mcp"}),
            serde_json::json!({"command": TEST_PROGRAM, "args": ["mcp", "--harness", "kiro"], "timeout": 600000}),
            serde_json::json!({"command": "other", "args": ["mcp", "--harness", "kiro"]}),
        ] {
            assert_eq!(
                classify(HarnessKind::Kiro, &customised),
                EntryState::Customised,
                "{customised}"
            );
        }
        assert_eq!(
            classify(
                HarnessKind::Kiro,
                &serde_json::json!({"command": "crystalline", "args": ["mcp"]})
            ),
            EntryState::Ours
        );
        assert_eq!(
            classify(
                HarnessKind::Kiro,
                &serde_json::json!({"command": "crystalline", "args": ["mcp", "--harness", "gemini"]})
            ),
            EntryState::Ours
        );
    }

    #[test]
    fn install_then_uninstall_gives_the_users_file_back() {
        for (k, original, program) in [
            (HarnessKind::Cursor, CURSOR_MCP, TEST_PROGRAM),
            (HarnessKind::Kiro, KIRO_MCP, TEST_PROGRAM),
        ] {
            let (state, edits) =
                plan_mcp_install(k, Some(&parse_value(original).unwrap()), program).unwrap();
            assert_eq!(state, EntryState::Missing);
            let with = apply_edits(Some(original), &edits).unwrap().unwrap();
            let (again, none) =
                plan_mcp_install(k, Some(&parse_value(&with).unwrap()), program).unwrap();
            assert_eq!((again, none.len()), (EntryState::UpToDate, 0));
            let (_, edits) = plan_mcp_uninstall(k, &parse_value(&with).unwrap(), false).unwrap();
            assert_eq!(apply_edits(Some(&with), &edits).unwrap().unwrap(), original);
        }
    }

    #[test]
    fn a_customised_entry_survives_uninstall_unless_forced() {
        let text = "{\"mcpServers\": {\"crystalline\": {\"command\": \"crystalline\", \"args\": [\"mcp\", \"--harness\", \"gemini\"], \"env\": {\"X\": \"1\"}}}}";
        let root = parse_value(text).unwrap();
        let (state, edits) = plan_mcp_uninstall(HarnessKind::Gemini, &root, false).unwrap();
        assert_eq!((state, edits.len()), (EntryState::Customised, 0));
        let (_, edits) = plan_mcp_uninstall(HarnessKind::Gemini, &root, true).unwrap();
        assert_eq!(edits.len(), 1);
    }

    #[test]
    fn an_mcp_servers_that_is_not_an_object_is_refused() {
        let root = parse_value("{\"mcpServers\": [1]}").unwrap();
        let err = plan_mcp_install(HarnessKind::Gemini, Some(&root), "crystalline").unwrap_err();
        assert!(err.contains("mcpServers"), "{err}");
        let root = parse_value("[1]").unwrap();
        assert!(plan_mcp_install(HarnessKind::Gemini, Some(&root), "crystalline").is_err());
    }

    #[test]
    fn an_older_entry_is_repaired_in_one_set_and_statuses_follow() {
        let text = "{\"mcpServers\": {\"crystalline\": {\"command\": \"crystalline\", \"args\": [\"mcp\"]}}}";
        let root = parse_value(text).unwrap();
        let (state, edits) =
            plan_mcp_install(HarnessKind::Kiro, Some(&root), "crystalline").unwrap();
        assert_eq!((state, edits.len()), (EntryState::Ours, 1));
        assert_eq!(install_status(state), "repaired");
        // Bare written where the profile now wants an absolute path.
        let bare = parse_value(
            "{\"mcpServers\": {\"crystalline\": {\"type\": \"stdio\", \"command\": \"crystalline\", \"args\": [\"mcp\", \"--harness\", \"cursor\"]}}}",
        )
        .unwrap();
        let (state, edits) =
            plan_mcp_install(HarnessKind::Cursor, Some(&bare), TEST_PROGRAM).unwrap();
        assert_eq!((state, edits.len()), (EntryState::Ours, 1));
        assert_eq!(install_status(EntryState::UpToDate), "already-present");
        assert_eq!(
            install_status(EntryState::Customised),
            "already-present-customised"
        );
        assert_eq!(
            uninstall_status(EntryState::Customised, false),
            "kept-customised"
        );
        assert_eq!(
            uninstall_status(EntryState::Customised, true),
            "removed-forced"
        );
        assert_eq!(uninstall_status(EntryState::Missing, false), "not-present");
        assert_eq!(uninstall_status(EntryState::Ours, false), "removed");
    }

    fn cursor_root(command: &str) -> serde_json::Value {
        serde_json::json!({"mcpServers": {"crystalline": {"type": "stdio", "command": command, "args": ["mcp", "--harness", "cursor"]}}})
    }

    #[test]
    fn a_command_that_differs_from_the_wanted_program_is_repaired() {
        let wanted = TEST_PROGRAM;
        // A dead absolute path from another prefix, and a bare command.
        for old in [TEST_OTHER_PROGRAM, "crystalline"] {
            let (state, edits) =
                plan_mcp_install(HarnessKind::Cursor, Some(&cursor_root(old)), wanted).unwrap();
            assert_eq!((state, edits.len()), (EntryState::Ours, 1), "{old}");
            assert_eq!(install_status(state), "repaired");
        }
        // Already equal to the wanted program: nothing to do.
        let (state, edits) =
            plan_mcp_install(HarnessKind::Cursor, Some(&cursor_root(wanted)), wanted).unwrap();
        assert_eq!((state, edits.len()), (EntryState::UpToDate, 0));
        assert_eq!(install_status(state), "already-present");
        // A live stored path arrives as the wanted program, so it stays.
        let live = TEST_OTHER_PROGRAM;
        let (state, edits) =
            plan_mcp_install(HarnessKind::Cursor, Some(&cursor_root(live)), live).unwrap();
        assert_eq!((state, edits.len()), (EntryState::UpToDate, 0));
    }

    #[test]
    fn a_customised_entry_is_untouched_whatever_the_program() {
        let root = serde_json::json!({"mcpServers": {"crystalline": {"command": TEST_OTHER_PROGRAM, "args": ["mcp", "--harness", "kiro", "--db", "/x"], "env": {"A": "1"}}}});
        let (state, edits) =
            plan_mcp_install(HarnessKind::Kiro, Some(&root), TEST_PROGRAM).unwrap();
        assert_eq!((state, edits.len()), (EntryState::Customised, 0));
    }

    #[test]
    fn uninstall_refuses_a_file_it_cannot_read_like_install_does() {
        let root = parse_value("{\"mcpServers\": [1]}").unwrap();
        let err = plan_mcp_uninstall(HarnessKind::Gemini, &root, false).unwrap_err();
        assert!(err.contains("mcpServers"), "{err}");
    }

    #[test]
    fn the_manual_hint_names_the_file_and_the_entry() {
        let hint = manual_hint(
            HarnessKind::Gemini,
            "crystalline",
            std::path::Path::new("/h/.gemini/settings.json"),
        );
        assert!(hint.starts_with("Add this under mcpServers in /h/.gemini/settings.json: "));
        assert!(
            hint.contains("\"--harness\"") && hint.contains("\"gemini\""),
            "{hint}"
        );
    }

    /// A row with nested keys and a command array. No harness is asked.
    const NESTED: EntryRow = EntryRow {
        keys: &["mcp", "servers"],
        shape: EntryShape::CommandArray,
        id: "nested",
    };

    fn nested_entry(command: Value) -> Value {
        serde_json::json!({"type": "local", "command": command})
    }

    #[test]
    fn a_command_array_entry_holds_program_and_arguments_in_one_list() {
        assert_eq!(
            desired_entry(NESTED, "crystalline").to_value(),
            serde_json::json!({"type": "local", "command": ["crystalline", "mcp", "--harness", "nested"]})
        );
    }

    #[test]
    fn a_command_array_is_read_back_by_its_shape() {
        for (command, state) in [
            (
                serde_json::json!([TEST_PROGRAM, "mcp", "--harness", "nested"]),
                EntryState::UpToDate,
            ),
            (serde_json::json!(["crystalline", "mcp"]), EntryState::Ours),
            (
                serde_json::json!(["crystalline", "mcp", "--harness", "gemini"]),
                EntryState::Ours,
            ),
            (
                serde_json::json!(["crystalline", "mcp", "--harness", "nested", 1]),
                EntryState::Customised,
            ),
            (
                serde_json::json!([1, "mcp", "--harness", "nested"]),
                EntryState::Customised,
            ),
            (
                serde_json::json!(["other", "mcp", "--harness", "nested"]),
                EntryState::Customised,
            ),
            (
                serde_json::json!(["crystalline", "mcp", "--db", "/x"]),
                EntryState::Customised,
            ),
            (serde_json::json!([]), EntryState::Customised),
            (serde_json::json!("crystalline"), EntryState::Customised),
        ] {
            assert_eq!(
                classify(NESTED, &nested_entry(command.clone())),
                state,
                "{command}"
            );
        }
        // Without its type the entry is ours, but it needs a repair.
        assert_eq!(
            classify(
                NESTED,
                &serde_json::json!({"command": ["crystalline", "mcp", "--harness", "nested"]})
            ),
            EntryState::Ours
        );
        // The other shapes do not read a command array.
        assert_eq!(
            classify(
                HarnessKind::Kiro,
                &serde_json::json!({"command": ["crystalline", "mcp", "--harness", "kiro"]})
            ),
            EntryState::Customised
        );
    }

    /// No harness fills in a default beside a command array, so any other
    /// key there was set by a person, whatever its value.
    #[test]
    fn a_key_a_person_set_beside_a_command_array_is_theirs() {
        for (key, value) in [
            ("disabled", serde_json::json!(false)),
            ("disabled", serde_json::json!(true)),
            ("environment", serde_json::json!({})),
            ("codemode", serde_json::json!(true)),
            ("args", serde_json::json!([])),
            ("type", serde_json::json!("remote")),
        ] {
            let mut entry = nested_entry(serde_json::json!([
                "crystalline",
                "mcp",
                "--harness",
                "nested"
            ]));
            entry[key] = value;
            assert_eq!(classify(NESTED, &entry), EntryState::Customised, "{entry}");
            let root = serde_json::json!({"mcp": {"servers": {"crystalline": entry}}});
            let (_, edits) = plan_mcp_install(NESTED, Some(&root), TEST_PROGRAM).unwrap();
            assert!(edits.is_empty());
            let (_, edits) = plan_mcp_uninstall(NESTED, &root, false).unwrap();
            assert!(edits.is_empty());
        }
    }

    #[test]
    fn a_command_array_with_another_program_is_repaired() {
        let root = serde_json::json!({"mcp": {"servers": {"crystalline":
            nested_entry(serde_json::json!([TEST_OTHER_PROGRAM, "mcp", "--harness", "nested"]))}}});
        let (state, edits) = plan_mcp_install(NESTED, Some(&root), TEST_PROGRAM).unwrap();
        assert_eq!((state, edits.len()), (EntryState::Ours, 1));
        let (state, edits) = plan_mcp_install(NESTED, Some(&root), TEST_OTHER_PROGRAM).unwrap();
        assert_eq!((state, edits.len()), (EntryState::UpToDate, 0));
    }

    /// Install into `original`, check that a second install changes nothing,
    /// uninstall, and return the texts after the install and the uninstall.
    fn nested_round_trip(original: &str) -> (String, String) {
        let root = parse_value(original).unwrap();
        let (state, edits) = plan_mcp_install(NESTED, Some(&root), "crystalline").unwrap();
        assert_eq!(state, EntryState::Missing);
        let with = apply_edits(Some(original), &edits).unwrap().unwrap();
        let root = parse_value(&with).unwrap();
        assert!(holds_entry(NESTED, &root), "{with}");
        let (again, none) = plan_mcp_install(NESTED, Some(&root), "crystalline").unwrap();
        assert_eq!((again, none.len()), (EntryState::UpToDate, 0));
        let (_, edits) = plan_mcp_uninstall(NESTED, &root, false).unwrap();
        let without = apply_edits(Some(&with), &edits).unwrap().unwrap();
        (with, without)
    }

    #[test]
    fn nested_keys_are_created_and_only_what_became_empty_goes() {
        // No `mcp` at all: both maps come and go.
        let original = "{\n  // mine\n  \"theme\": \"dark\"\n}\n";
        let (with, without) = nested_round_trip(original);
        assert_eq!(
            parse_value(&with).unwrap()["mcp"]["servers"]["crystalline"]["type"],
            "local"
        );
        assert_eq!(without, original);

        // An older entry directly under `mcp` stays, and so does `mcp`.
        let original = "{\n  \"mcp\": {\n    // an older entry\n    \"old\": { \"type\": \"local\", \"command\": [\"x\"] }\n  }\n}\n";
        let (with, without) = nested_round_trip(original);
        assert_eq!(
            parse_value(&with).unwrap()["mcp"]["old"],
            parse_value(original).unwrap()["mcp"]["old"]
        );
        assert_eq!(without, original);

        // Another server in the map keeps the map.
        let original = "{\n  \"mcp\": {\n    \"servers\": {\n      \"other\": { \"type\": \"local\", \"command\": [\"x\"] }\n    }\n  }\n}\n";
        assert_eq!(nested_round_trip(original).1, original);
    }

    #[test]
    fn a_nested_key_that_is_not_an_object_is_named_by_its_path() {
        for (text, name) in [
            ("{\"mcp\": 1}", "\"mcp\" is not"),
            ("{\"mcp\": {\"servers\": []}}", "\"mcp.servers\" is not"),
        ] {
            let root = parse_value(text).unwrap();
            assert!(!holds_entry(NESTED, &root));
            let err = plan_mcp_install(NESTED, Some(&root), "crystalline").unwrap_err();
            assert!(err.starts_with(name), "{err}");
        }
    }

    /// An entry named `crystalline` directly under `mcp` is the older
    /// format, not the one in the server map.
    #[test]
    fn an_entry_beside_the_server_map_is_not_ours() {
        let root = serde_json::json!({"mcp": {"crystalline": {"type": "local", "command": ["crystalline", "mcp"]}}});
        assert!(!holds_entry(NESTED, &root));
        let (state, _) = plan_mcp_uninstall(NESTED, &root, true).unwrap();
        assert_eq!(state, EntryState::Missing);
    }

    #[test]
    fn the_stored_program_is_read_by_the_rows_keys_and_shape() {
        let nested = serde_json::json!({"mcp": {"servers": {"crystalline":
            nested_entry(serde_json::json!([TEST_PROGRAM, "mcp"]))}}});
        assert_eq!(
            stored_program(NESTED, &nested).as_deref(),
            Some(TEST_PROGRAM)
        );
        assert_eq!(stored_program(HarnessKind::Cursor, &nested), None);
        assert_eq!(
            stored_program(HarnessKind::Cursor, &cursor_root(TEST_PROGRAM)).as_deref(),
            Some(TEST_PROGRAM)
        );
        assert_eq!(
            stored_program(HarnessKind::Cursor, &cursor_root("other")),
            None
        );
    }

    #[test]
    fn the_manual_hint_names_the_joined_key_path() {
        let hint = manual_hint(NESTED, "crystalline", Path::new("/h/tool.json"));
        assert!(
            hint.starts_with("Add this under mcp.servers in /h/tool.json: "),
            "{hint}"
        );
    }
}

//! Which tool calls are something a person did, for the usage metrics
//! (0.42.0).

use crystalline_core::metrics::Action;

/// What a finished call of the tool `name` counts as. `None` for a tool that
/// an agent uses to find its way or to look after a domain, and for a name no
/// tool has.
pub(crate) fn tool_action(name: &str) -> Option<Action> {
    Some(match name {
        "search_engrams" => Action::Search,
        "read_engram" | "build_context" | "recent_activity" | "browse_domain"
        | "read_reflection" => Action::Read,
        "write_engram" | "edit_engram" | "move_engram" | "split_engram" | "delete_engram"
        | "write_reflection" | "resolve_conflict" | "discard_changes" => Action::Write,
        "discuss" => Action::Discuss,
        "share_changes" | "withdraw_proposal" => Action::Share,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::remote_ctl::REMOTE_TOOLS;

    /// What each tool counts as. A new tool is added here once somebody has
    /// decided it: an action when a person reads, searches, writes, discusses
    /// or shares with it, else to `NONE`.
    const COUNTED: &[(Action, &[&str])] = &[
        (Action::Search, &["search_engrams"]),
        (
            Action::Read,
            &[
                "read_engram",
                "build_context",
                "recent_activity",
                "browse_domain",
                "read_reflection",
            ],
        ),
        (
            Action::Write,
            &[
                "write_engram",
                "edit_engram",
                "move_engram",
                "split_engram",
                "delete_engram",
                "write_reflection",
                "resolve_conflict",
                "discard_changes",
            ],
        ),
        (Action::Discuss, &["discuss"]),
        (Action::Share, &["share_changes", "withdraw_proposal"]),
    ];
    const NONE: &[&str] = &[
        "list_domains",
        "validate_engrams",
        "infer_schema",
        "vocabulary",
        "evolve_engrams",
        "reflect",
        "engram_facts",
        "update_domain",
        "origin_status",
        "configure",
        "skills",
        "provision",
        "add_domain",
        "remove_domain",
    ];

    #[test]
    fn every_tool_has_a_decision() {
        let mut tools: BTreeSet<&str> = REMOTE_TOOLS.iter().copied().collect();
        tools.extend(crate::mcp::tool_names());
        let mut decided: BTreeSet<&str> = NONE.iter().copied().collect();
        for (action, names) in COUNTED {
            for name in *names {
                assert_eq!(tool_action(name), Some(*action), "{name}");
                assert!(decided.insert(name), "{name} is named twice");
            }
        }
        for name in NONE {
            assert_eq!(tool_action(name), None, "{name}");
        }
        assert_eq!(tools, decided);
        assert_eq!(tool_action("the-salary-of-ada"), None);
    }
}

//! Reading back who an agent's stored name stands for.
//!
//! An agent's write is stored under the name the MCP server composes (the
//! service crate's `mcp::compose_actor`): `<client>/<version> for <login>`, or
//! `<client>/<version> for agent:<name>` for an agent of the loops. A thread
//! entry keeps the spaces, and `sanitize_name` turns the colon into one too;
//! `generated.by` has hyphens where the spaces were. This module takes such a
//! text apart, so that an answer can show it with a display name. It looks
//! nothing up and changes nothing stored.

use crystalline_identity::scope::agent_of_key;

use crate::engine::ACTOR_MAX_CHARS;

/// The join as a thread entry stores it, and as `generated.by` does.
const SPACED_JOIN: &str = " for ";
const HYPHEN_JOIN: &str = "-for-";

/// Who an agent worked for, as its stored name says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorksFor<'a> {
    /// The account with this login.
    Login(&'a str),
    /// Nobody: it is this agent of the loops itself.
    Itself(&'a str),
    /// The name says only which client it was.
    Unsaid,
}

/// An agent's stored name, taken apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentName<'a> {
    /// The client's own name, without its version.
    pub client: &'a str,
    pub works_for: WorksFor<'a>,
}

impl<'a> AgentName<'a> {
    /// Take `text` apart, or `None` when it can be read in more than one way
    /// or names a person or a job (`human:`, `process:`): such a text is
    /// shown as it is stored.
    ///
    /// Spaces before hyphens: a login holds no space, so ` for ` is the join
    /// wherever it stands, and a `-for-` beside it belongs to a login or a
    /// client. A second ` for ` comes from a colon or a parenthesis that
    /// `sanitize_name` replaced, and nothing tells which one is the join.
    ///
    /// With hyphens the first `-for-` is the join: the server takes the word
    /// out of every client name, while a login may hold it. A text of nearly
    /// the full length may be a login that left no room for a client, so
    /// there a `-for-` proves nothing.
    pub fn parse(text: &'a str) -> Option<AgentName<'a>> {
        let text = text.trim();
        if let Some((kind, _)) = text.split_once(':')
            && (kind.eq_ignore_ascii_case("human") || kind.eq_ignore_ascii_case("process"))
        {
            return None;
        }
        if let Some((client, who)) = text.split_once(SPACED_JOIN) {
            return if who.contains(SPACED_JOIN) {
                None
            } else {
                Self::joined(client, who)
            };
        }
        if text.chars().count() + HYPHEN_JOIN.len() >= ACTOR_MAX_CHARS {
            return None;
        }
        if let Some((client, who)) = text.split_once(HYPHEN_JOIN) {
            return Self::joined(client, who);
        }
        // A colon is another convention's, not a client's version.
        (!text.is_empty() && !text.contains(':')).then(|| AgentName {
            client: without_version(text),
            works_for: WorksFor::Unsaid,
        })
    }

    fn joined(client: &'a str, who: &'a str) -> Option<AgentName<'a>> {
        let (client, who) = (without_version(client.trim()), who.trim());
        if client.is_empty() || who.is_empty() {
            return None;
        }
        let works_for = match agent_of_key(who).or_else(|| who.strip_prefix("agent ")) {
            Some(name) => WorksFor::Itself(name.trim()),
            None => WorksFor::Login(who),
        };
        Some(AgentName { client, works_for })
    }

    /// The name a person reads. `shown` is the display name of the account or
    /// of the agent of the loops, or its stored name when it has none.
    pub fn display(&self, shown: Option<&str>) -> String {
        match self.works_for {
            WorksFor::Login(login) => format!("{} for {}", self.client, shown.unwrap_or(login)),
            WorksFor::Itself(name) => shown.unwrap_or(name).to_string(),
            WorksFor::Unsaid => self.client.to_string(),
        }
    }
}

/// `client` without the `/<version>` at its end. The slash of a scoped
/// package name (`@scope/name`) is part of the name.
fn without_version(client: &str) -> &str {
    match client.rsplit_once('/') {
        Some((name, _))
            if !name.trim().is_empty() && (!name.starts_with('@') || name.contains('/')) =>
        {
            name.trim()
        }
        _ => client,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str) -> Option<String> {
        AgentName::parse(text).map(|name| name.display(None))
    }

    #[test]
    fn both_spellings_read_the_same() {
        for text in ["claude-code/2.0 for ada", "claude-code/2.0-for-ada"] {
            assert_eq!(
                AgentName::parse(text),
                Some(AgentName {
                    client: "claude-code",
                    works_for: WorksFor::Login("ada")
                }),
                "{text}"
            );
        }
        for text in [
            "claude-code/2.0 for agent nightly",
            "claude-code/2.0-for-agent:nightly",
            "claude-code/2.0 for agent:nightly",
        ] {
            assert_eq!(
                AgentName::parse(text).unwrap().works_for,
                WorksFor::Itself("nightly"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_login_keeps_its_own_join() {
        for text in ["cli/1 for bob-for-ada", "cli/1-for-bob-for-ada"] {
            assert_eq!(
                AgentName::parse(text).unwrap().works_for,
                WorksFor::Login("bob-for-ada"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_client_alone_loses_its_version_only() {
        assert_eq!(shown("claude-code/2.0").as_deref(), Some("claude-code"));
        assert_eq!(shown("claude-code").as_deref(), Some("claude-code"));
        assert_eq!(shown("@acme/bot").as_deref(), Some("@acme/bot"));
        assert_eq!(shown("@acme/bot/1.2").as_deref(), Some("@acme/bot"));
        assert_eq!(shown("/2.0").as_deref(), Some("/2.0"));
    }

    #[test]
    fn what_reads_in_two_ways_is_not_read() {
        for text in [
            "",
            "human:bob-for-ada",
            "Process:bot-for-ada",
            "x for ada for bob",
            "mailto:x/1",
            "-for-ada",
            "cli/1-for-",
        ] {
            assert_eq!(AgentName::parse(text), None, "{text:?}");
        }
        let long_login = format!("{}-for-ada", "x".repeat(ACTOR_MAX_CHARS - 13));
        assert_eq!(AgentName::parse(&long_login), None);
    }
}

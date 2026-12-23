//! Display names beside the login names an answer shows.
//!
//! Stored data keeps the login name: it is the stable identity, it is written
//! to files that are backed up, and a display name can change. So an answer
//! that names a person gets the display name resolved when it is built, as an
//! optional field beside the login: `display` inside an object that already
//! has `name` (a thread entry's `author`), or `<field>_display` beside a plain
//! string field (`changed_by_display`, `owner_display`). A name with no
//! account, or an account whose display name is its login, gets no field, and
//! the UI shows the login as it is.
//!
//! An agent is stored as `<client>/<version> for <login>`, or as
//! `<client>/<version> for agent:<name>` when it is an agent of the loops
//! ([`crystalline_engine::agent_name`]). It gets the same field: the client
//! without its version, for the person by the display name, or the agent's
//! own display name.
//!
//! The lookup adds a readable form to a name the answer already shows, so it
//! checks no rights of its own. When the accounts store cannot be read the
//! answer goes out without display names rather than failing.

use std::collections::{BTreeSet, HashMap, HashSet};

use crystalline_engine::agent_name::{AgentName, WorksFor};
use serde_json::{Map, Value};

use crate::auth_store::AuthStore;

/// Login name to display name, for the names that have one.
pub(crate) type Displays = HashMap<String, String>;

/// The display names of `names`; empty when the store cannot be read.
pub(crate) async fn lookup<'a>(
    auth: &AuthStore,
    names: impl IntoIterator<Item = &'a str>,
) -> Displays {
    match auth.display_names(names).await {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!(error = %e, "display names could not be read; answering logins only");
            Displays::new()
        }
    }
}

/// The names an answer shows, sorted by what they are.
#[derive(Debug, Default)]
struct Wanted {
    /// Logins of accounts.
    people: BTreeSet<String>,
    /// Stored names of agents.
    agents: BTreeSet<String>,
}

impl Wanted {
    /// A name with nothing beside it that says whether a person or an agent
    /// bears it.
    fn either(&mut self, name: &str) {
        self.people.insert(name.to_string());
        if reads_as_agent(name) {
            self.agents.insert(name.to_string());
        }
    }

    fn is_empty(&self) -> bool {
        self.people.is_empty() && self.agents.is_empty()
    }
}

/// Whether a name that may also be a login is an agent's: it says so with a
/// space, which no login holds, or with the version of a client.
fn reads_as_agent(name: &str) -> bool {
    name.contains(' ') || name.contains('/')
}

/// What [`Wanted`] is shown as.
#[derive(Debug, Default)]
struct Shown {
    /// Login to display name, for the accounts that have one.
    people: Displays,
    /// Every name asked for that is an account, with a display name or not.
    accounts: HashSet<String>,
    /// An agent's stored name to the name a person reads, where they differ.
    agents: Displays,
}

impl Shown {
    /// Read the display names of `wanted`: one lookup of accounts and one of
    /// agents, whatever the number of names. When a store cannot be read, its
    /// names stay as they are stored.
    async fn read(auth: &AuthStore, wanted: &Wanted) -> Shown {
        let parsed: Vec<(&String, AgentName<'_>)> = wanted
            .agents
            .iter()
            .filter_map(|text| Some((text, AgentName::parse(text)?)))
            .collect();
        let logins = parsed.iter().filter_map(|(_, name)| match name.works_for {
            // The accounts fold a name before they look for it, and a name
            // that is not exactly the login is no proof of who it was.
            WorksFor::Login(login) if login.to_lowercase() == login => Some(login),
            _ => None,
        });
        let people = wanted.people.iter().map(String::as_str);
        let accounts = match auth.account_displays(people.chain(logins)).await {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(error = %e, "display names could not be read; answering stored names only");
                return Shown::default();
            }
        };
        let loops: BTreeSet<&str> = parsed
            .iter()
            .filter_map(|(_, name)| match name.works_for {
                WorksFor::Itself(agent) => Some(agent),
                _ => None,
            })
            .collect();
        let loops = match auth.agent_displays(loops).await {
            Ok(found) => Some(found),
            Err(e) => {
                tracing::warn!(error = %e, "the display names of agents could not be read; answering stored names only");
                None
            }
        };
        let agents = parsed
            .into_iter()
            .filter_map(|(text, name)| {
                let shown = match name.works_for {
                    WorksFor::Login(login) => accounts.get(login),
                    WorksFor::Itself(agent) => loops.as_ref()?.get(agent),
                    WorksFor::Unsaid => None,
                };
                let shown = name.display(shown.and_then(|display| display.as_deref()));
                (shown != *text).then(|| (text.clone(), shown))
            })
            .collect();
        Shown {
            accounts: accounts.keys().cloned().collect(),
            people: accounts
                .into_iter()
                .filter_map(|(name, display)| Some((name, display?)))
                .collect(),
            agents,
        }
    }

    /// The name shown for a name that may be a person's or an agent's. An
    /// account is one first: its login may read like an agent's name.
    fn either(&self, name: &str) -> Option<&String> {
        self.people.get(name).or_else(|| {
            let agent = reads_as_agent(name) && !self.accounts.contains(name);
            agent.then(|| self.agents.get(name)).flatten()
        })
    }

    /// The name shown for a thread's `{ name, agent }`.
    fn author(&self, author: &Value) -> Option<&String> {
        let (name, agent) = author_name(author)?;
        if agent {
            self.agents.get(name)
        } else {
            self.people.get(name)
        }
    }
}

/// The display name of one login, or `None`.
pub(crate) async fn one(auth: &AuthStore, name: &str) -> Option<String> {
    lookup(auth, [name]).await.remove(name)
}

/// Set `<field>_display` on `obj` when its string field `field` names an
/// account with a display name.
pub(crate) fn set_beside(obj: &mut Map<String, Value>, field: &str, displays: &Displays) {
    let display = obj
        .get(field)
        .and_then(Value::as_str)
        .and_then(|name| displays.get(name))
        .cloned();
    if let Some(display) = display {
        obj.insert(format!("{field}_display"), Value::String(display));
    }
}

/// The value of `<field>_display` for a login, as an `Option` for a typed
/// answer.
pub(crate) fn beside(name: Option<&str>, displays: &Displays) -> Option<String> {
    name.and_then(|n| displays.get(n)).cloned()
}

/// Add display names to a Reflection answer, wherever it names a person or
/// an agent: the `author` (`{ name, agent }`) of a thread entry, the entries
/// of `people` (the summary), the logins of `changed_by` (queue items, as
/// `changed_by_display`, a map from login to display name), `disclosed.by`
/// (as `disclosed.by_display`) and `refresh_requested.by` (as
/// `refresh_requested.by_display`).
pub(crate) async fn enrich_reflection(auth: &AuthStore, answer: &mut Value) {
    let mut wanted = Wanted::default();
    collect(answer, &mut wanted);
    if wanted.is_empty() {
        return;
    }
    annotate(answer, &Shown::read(auth, &wanted).await);
}

/// Add `<key>_display` beside every string field named one of `keys`,
/// anywhere in `answer`, when it names an account with a display name other
/// than its login.
pub(crate) async fn enrich_fields(auth: &AuthStore, answer: &mut Value, keys: &[&str]) {
    fn collect(v: &Value, keys: &[&str], names: &mut BTreeSet<String>) {
        match v {
            Value::Object(obj) => {
                for (k, c) in obj {
                    if keys.contains(&k.as_str())
                        && let Some(n) = c.as_str()
                    {
                        names.insert(n.to_string());
                    }
                    collect(c, keys, names);
                }
            }
            Value::Array(items) => items.iter().for_each(|i| collect(i, keys, names)),
            _ => {}
        }
    }
    fn annotate(v: &mut Value, keys: &[&str], displays: &Displays) {
        match v {
            Value::Object(obj) => {
                for key in keys {
                    set_beside(obj, key, displays);
                }
                obj.values_mut().for_each(|c| annotate(c, keys, displays));
            }
            Value::Array(items) => items.iter_mut().for_each(|i| annotate(i, keys, displays)),
            _ => {}
        }
    }
    let mut names = BTreeSet::new();
    collect(answer, keys, &mut names);
    if names.is_empty() {
        return;
    }
    let displays = lookup(auth, names.iter().map(String::as_str)).await;
    if !displays.is_empty() {
        annotate(answer, keys, &displays);
    }
}

/// Add display names to an answer about draft holders (the sync status's
/// `drafts`, the domain's `actors`, a review-mode plan): `actor_display`
/// beside every string `actor`, and `actors_display`, a map from name to
/// display name, beside every list of names `actors`. A draft holder is an
/// account, an agent of the loops or the machine owner; accounts and agents
/// share one namespace, so a name is only ever one of them.
pub(crate) async fn enrich_actors(auth: &AuthStore, answer: &mut Value) {
    let mut names = BTreeSet::new();
    collect_actors(answer, &mut names);
    if names.is_empty() {
        return;
    }
    let mut displays = lookup(auth, names.iter().map(String::as_str)).await;
    match auth.agent_displays(names.iter().map(String::as_str)).await {
        Ok(agents) => displays.extend(
            agents
                .into_iter()
                .filter_map(|(name, display)| Some((name, display?))),
        ),
        Err(e) => {
            tracing::warn!(error = %e, "the display names of agents could not be read; answering stored names only");
        }
    }
    if !displays.is_empty() {
        annotate_actors(answer, &displays);
    }
}

fn collect_actors(v: &Value, names: &mut BTreeSet<String>) {
    match v {
        Value::Object(obj) => {
            if let Some(a) = obj.get("actor").and_then(Value::as_str) {
                names.insert(a.to_string());
            }
            for a in obj
                .get("actors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                names.insert(a.to_string());
            }
            obj.values().for_each(|c| collect_actors(c, names));
        }
        Value::Array(items) => items.iter().for_each(|i| collect_actors(i, names)),
        _ => {}
    }
}

fn annotate_actors(v: &mut Value, displays: &Displays) {
    match v {
        Value::Object(obj) => {
            set_beside(obj, "actor", displays);
            let listed: Option<Map<String, Value>> =
                obj.get("actors").and_then(Value::as_array).map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .filter_map(|n| {
                            displays
                                .get(n)
                                .map(|d| (n.to_string(), Value::String(d.clone())))
                        })
                        .collect()
                });
            if let Some(map) = listed.filter(|m| !m.is_empty()) {
                obj.insert("actors_display".to_string(), Value::Object(map));
            }
            obj.values_mut().for_each(|c| annotate_actors(c, displays));
        }
        Value::Array(items) => items.iter_mut().for_each(|i| annotate_actors(i, displays)),
        _ => {}
    }
}

/// The name shown for a change's `actor`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ChangeActor {
    pub(crate) display: String,
    /// Whether it is an agent's.
    pub(crate) agent: bool,
}

/// The name shown for a change's `actor`, or `None` when it is shown as it
/// is: a person actor (`human:<login>`), an account's own name on a change
/// announced by scope, or an agent's stored name.
pub(crate) async fn change_actor(auth: &AuthStore, actor: &str) -> Option<ChangeActor> {
    let person = |display: String| ChangeActor {
        display,
        agent: false,
    };
    if let Some(login) = human_login(actor) {
        return one(auth, login).await.map(person);
    }
    let mut wanted = Wanted::default();
    wanted.either(actor);
    // An engram's change names its writer with hyphens, also a client
    // without a version.
    wanted.agents.insert(actor.to_string());
    let shown = Shown::read(auth, &wanted).await;
    if shown.accounts.contains(actor) {
        return shown.people.get(actor).cloned().map(person);
    }
    shown.agents.get(actor).cloned().map(|display| ChangeActor {
        display,
        agent: true,
    })
}

/// The login inside an OKF actor that names a person (`human:<login>`).
fn human_login(actor: &str) -> Option<&str> {
    let (kind, login) = actor.split_once(':')?;
    (kind.eq_ignore_ascii_case("human") && !login.is_empty()).then_some(login)
}

/// Add display names to an engram read: `draft_owner_display` beside
/// `draft_owner`, and `actor_display`, a map from an actor in the
/// frontmatter's `generated.by` and `verified[].by` to the name a person
/// reads: a person (`human:<login>`) or an agent (`<client>/<version>`, with
/// `-for-<login>` or `-for-agent:<name>` after it). The frontmatter itself is
/// left as written.
pub(crate) async fn enrich_engram(auth: &AuthStore, read: &mut Value) {
    let Some(obj) = read.as_object_mut() else {
        return;
    };
    let fm = obj.get("frontmatter");
    let extra = fm.and_then(|f| f.get("extra"));
    let mut actors: Vec<String> = Vec::new();
    if let Some(by) = fm
        .and_then(|f| f.get("generated"))
        .and_then(|g| g.get("by"))
        .and_then(Value::as_str)
    {
        actors.push(by.to_string());
    }
    // The trail is a typed field, or under `extra` when its entries are not
    // in the typed shape (a bare date, say): a reader shows either.
    for v in [fm, extra]
        .into_iter()
        .flatten()
        .filter_map(|f| f.get("verified").and_then(Value::as_array))
        .flatten()
    {
        if let Some(by) = v.get("by").and_then(Value::as_str) {
            actors.push(by.to_string());
        }
    }
    let owner = obj.get("draft_owner").and_then(Value::as_str);
    let mut wanted = Wanted::default();
    for name in actors.iter().filter_map(|a| human_login(a)).chain(owner) {
        wanted.people.insert(name.to_string());
    }
    for actor in actors.iter().filter(|a| human_login(a).is_none()) {
        wanted.agents.insert(actor.clone());
        // Asked for as a login too, so that an account is never shown as an
        // agent for somebody else because its login reads like one.
        wanted.people.insert(actor.clone());
    }
    if wanted.is_empty() {
        return;
    }
    let shown = Shown::read(auth, &wanted).await;
    set_beside(obj, "draft_owner", &shown.people);
    let by_actor: Map<String, Value> = actors
        .into_iter()
        .filter_map(|actor| {
            let display = match human_login(&actor) {
                Some(login) => shown.people.get(login),
                None if shown.accounts.contains(&actor) => None,
                None => shown.agents.get(&actor),
            }?;
            Some((actor, Value::String(display.clone())))
        })
        .collect();
    if !by_actor.is_empty() {
        obj.insert("actor_display".to_string(), Value::Object(by_actor));
    }
}

/// The name in `{ name, agent }`, and whether it is an agent's.
fn author_name(v: &Value) -> Option<(&str, bool)> {
    let obj = v.as_object()?;
    let agent = obj.get("agent").and_then(Value::as_bool) == Some(true);
    Some((obj.get("name").and_then(Value::as_str)?, agent))
}

fn collect(v: &Value, wanted: &mut Wanted) {
    let author = |v: &Value, wanted: &mut Wanted| match author_name(v) {
        Some((name, true)) => {
            wanted.agents.insert(name.to_string());
        }
        Some((name, false)) => {
            wanted.people.insert(name.to_string());
        }
        None => {}
    };
    match v {
        Value::Object(obj) => {
            for (key, child) in obj {
                match key.as_str() {
                    "author" => author(child, wanted),
                    "people" => {
                        for p in child.as_array().into_iter().flatten() {
                            author(p, wanted);
                        }
                    }
                    "changed_by" => {
                        for n in child.as_array().into_iter().flatten() {
                            if let Some(n) = n.as_str() {
                                wanted.either(n);
                            }
                        }
                    }
                    "disclosed" | "refresh_requested" => {
                        if let Some(n) = child.get("by").and_then(Value::as_str) {
                            wanted.either(n);
                        }
                    }
                    _ => {}
                }
                collect(child, wanted);
            }
        }
        Value::Array(items) => items.iter().for_each(|i| collect(i, wanted)),
        _ => {}
    }
}

fn set_author(v: &mut Value, shown: &Shown) {
    let Some(display) = shown.author(v).cloned() else {
        return;
    };
    if let Some(obj) = v.as_object_mut() {
        obj.insert("display".to_string(), Value::String(display));
    }
}

fn annotate(v: &mut Value, shown: &Shown) {
    match v {
        Value::Object(obj) => {
            let changed_by: Option<Map<String, Value>> = obj
                .get("changed_by")
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .filter_map(|n| {
                            shown
                                .either(n)
                                .map(|d| (n.to_string(), Value::String(d.clone())))
                        })
                        .collect()
                });
            if let Some(map) = changed_by.filter(|m| !m.is_empty()) {
                obj.insert("changed_by_display".to_string(), Value::Object(map));
            }
            for (key, child) in obj.iter_mut() {
                match key.as_str() {
                    "author" => set_author(child, shown),
                    "people" => {
                        if let Some(items) = child.as_array_mut() {
                            items.iter_mut().for_each(|p| set_author(p, shown));
                        }
                    }
                    "disclosed" | "refresh_requested" => {
                        if let Some(d) = child.as_object_mut() {
                            let display = d
                                .get("by")
                                .and_then(Value::as_str)
                                .and_then(|by| shown.either(by))
                                .cloned();
                            if let Some(display) = display {
                                d.insert("by_display".to_string(), Value::String(display));
                            }
                        }
                    }
                    _ => {}
                }
                annotate(child, shown);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|i| annotate(i, shown)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What the accounts answer for ada ("Ada Lovelace"), bob (no display
    /// name) and an account whose login reads like an agent's name.
    fn shown() -> Shown {
        Shown {
            people: HashMap::from([
                ("ada".to_string(), "Ada Lovelace".to_string()),
                ("claude".to_string(), "Not An Agent".to_string()),
            ]),
            accounts: ["ada", "bob", "claude", "ci/2"].map(str::to_string).into(),
            agents: HashMap::from([
                (
                    "claude-code/2.0 for ada".to_string(),
                    "claude-code for Ada Lovelace".to_string(),
                ),
                ("ci/2".to_string(), "ci".to_string()),
            ]),
        }
    }

    #[test]
    fn a_reflection_answer_gets_display_names_beside_each_name() {
        let mut v = json!({
            "threads": [ { "entries": [
                { "author": { "name": "ada", "agent": false } },
                { "author": { "name": "claude", "agent": true } },
                { "author": { "name": "bob", "agent": false } },
                { "author": { "name": "claude-code/2.0 for ada", "agent": true } },
            ] } ],
            "people": [ { "name": "ada", "agent": false } ],
            "queue": [ { "changed_by": ["ada", "bob", "ci/2"] }, { "changed_by": ["bob"] } ],
            "sections": [ { "disclosed": { "by": "ada", "at": "2026-11-24" } } ],
            "page": { "refresh_requested": { "by": "claude-code/2.0 for ada",
                                             "at": "2026-11-25T14:03:07.412Z" } },
        });
        let mut wanted = Wanted::default();
        collect(&v, &mut wanted);
        assert_eq!(
            wanted.agents.iter().collect::<Vec<_>>(),
            ["ci/2", "claude", "claude-code/2.0 for ada"]
        );
        assert!(
            !wanted.people.contains("claude"),
            "an agent's name is never looked up as a login"
        );
        annotate(&mut v, &shown());
        let entries = &v["threads"][0]["entries"];
        assert_eq!(entries[0]["author"]["display"], "Ada Lovelace");
        assert!(entries[1]["author"].get("display").is_none());
        assert!(entries[2]["author"].get("display").is_none());
        assert_eq!(
            entries[3]["author"]["display"],
            "claude-code for Ada Lovelace"
        );
        assert_eq!(entries[3]["author"]["name"], "claude-code/2.0 for ada");
        assert_eq!(v["people"][0]["display"], "Ada Lovelace");
        assert_eq!(
            v["queue"][0]["changed_by_display"],
            json!({ "ada": "Ada Lovelace" }),
            "an account is no agent, whatever its login looks like"
        );
        assert!(v["queue"][1].get("changed_by_display").is_none());
        assert_eq!(v["sections"][0]["disclosed"]["by_display"], "Ada Lovelace");
        assert_eq!(
            v["page"]["refresh_requested"]["by_display"],
            "claude-code for Ada Lovelace"
        );
    }

    /// Accounts ada ("Ada Lovelace"), `bob-for-ada` ("Bob Stone"), `cli-for-ada`
    /// (no display name of its own) and the agent nightly ("Night Shift").
    async fn store() -> (tempfile::TempDir, AuthStore) {
        let dir = tempfile::tempdir().unwrap();
        let auth = AuthStore::open(&dir.path().join("web-auth.db"))
            .await
            .unwrap();
        for (name, display) in [
            ("ada", "Ada Lovelace"),
            ("bob-for-ada", "Bob Stone"),
            ("cli-for-ada", "cli-for-ada"),
        ] {
            auth.add_user(name, display, None, crate::Role::Editor, "pw12345678")
                .await
                .unwrap();
        }
        auth.add_agent(
            "nightly",
            Some("Night Shift"),
            crate::AgentLoops::Both,
            "ada",
            "",
            86_400,
        )
        .await
        .unwrap();
        (dir, auth)
    }

    #[tokio::test]
    async fn a_draft_holder_may_be_an_agent_of_the_loops() {
        let (_dir, auth) = store().await;
        let mut answer = json!({
            "actors": [ { "actor": "ada" }, { "actor": "nightly" }, { "actor": "owner" } ],
            "contested_paths": [ { "path": "a.md", "actors": ["ada", "nightly", "owner"] } ],
        });
        enrich_actors(&auth, &mut answer).await;
        assert_eq!(answer["actors"][0]["actor_display"], "Ada Lovelace");
        assert_eq!(answer["actors"][1]["actor_display"], "Night Shift");
        assert!(answer["actors"][2].get("actor_display").is_none());
        assert_eq!(
            answer["contested_paths"][0]["actors_display"],
            json!({ "ada": "Ada Lovelace", "nightly": "Night Shift" })
        );
    }

    /// A login may read like the name of ada's agent. It is an account all
    /// the same, also when it has no display name of its own.
    #[tokio::test]
    async fn an_account_whose_login_reads_like_an_agent_is_no_agent() {
        let (_dir, auth) = store().await;
        let mut read = json!({ "frontmatter": {
            "generated": { "by": "bob-for-ada" },
            "verified": [ { "by": "cli-for-ada" }, { "by": "codex-for-ada" } ],
        } });
        enrich_engram(&auth, &mut read).await;
        assert_eq!(
            read["actor_display"],
            json!({ "codex-for-ada": "codex for Ada Lovelace" })
        );

        let shown = |display: &str, agent| {
            Some(ChangeActor {
                display: display.to_string(),
                agent,
            })
        };
        for (actor, expected) in [
            ("bob-for-ada", shown("Bob Stone", false)),
            ("cli-for-ada", None),
            ("human:bob-for-ada", shown("Bob Stone", false)),
            ("codex-for-ada", shown("codex for Ada Lovelace", true)),
            ("codex-for-agent:nightly", shown("Night Shift", true)),
        ] {
            assert_eq!(change_actor(&auth, actor).await, expected, "{actor}");
        }
    }
}

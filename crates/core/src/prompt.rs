//! Routing prompt generation: `crystalline prompt system`.
//!
//! Static and dependency-free like [`crate::verify`]: given the global
//! config (registered domains plus `prompt.rules` path-glob filters) and a
//! workspace path, this reads each included domain's `MANIFEST.md` and
//! renders a compact routing block bound to the crystalline MCP server and
//! its exact tool names. Per the Purpose section of the project's house
//! rules, the block is framed as session onboarding: an agent is being
//! introduced to knowledge it already has, not handed a file listing.
//!
//! A domain whose `MANIFEST.md` is missing or unreadable never aborts the
//! run - it gets a placeholder routing line and a warning the caller can
//! print to stderr.
//!
//! Determinism contract: `generate_prompt`, `generate_prompt_unscoped` and
//! the three renderers (`render_text`, `render_json`, `render_instructions`)
//! are pure functions of their inputs (the config file and the MANIFESTs on
//! disk). No timestamps, process IDs, environment variables or other
//! environment-dependent values ever enter the output, and no unordered
//! iteration (a hash map, a hash set) drives ordering. `generate_prompt`
//! filters the config's registered order through a sorted inclusion set and
//! reorders preferred-first, while `generate_prompt_unscoped` sorts by name,
//! case-insensitively - the same comparison the domain listing applies, so the
//! onboarding block served at session start and the same index re-fetched
//! mid-session present the domains in one order.
//! `render_json` relies on `serde_json`'s stable field order. Identical
//! config plus identical on-disk MANIFESTs must render byte-identical output
//! every time, whether rendered twice in one process or by two separate
//! invocations of the binary, so a harness can cache the rendered prompt
//! across sessions. This contract binds every prompt kind added after
//! `system`, not only the one implemented today.
//!
//! Latency contract: prompt commands run in session-start hooks for AI
//! agents and must stay fast - the target is under 50ms wall-clock for 30
//! registered domains in a release build. The budget is the invariant, not
//! the mechanism used to hit it. The `system` kind stays inside it by
//! reading only the global config and each domain's `MANIFEST.md`, nothing
//! else. A future prompt kind may need information that only lives in the
//! database; when it does, a cold database open in the hook path is what
//! to avoid. Prefer, in order: serving the needed state from a running
//! daemon's always-current in-memory state over one fast socket round
//! trip, or precomputing or caching what the new kind needs so generation
//! stays inside the budget. Design every new prompt kind against the
//! latency budget, not against a hard ban on any particular data source.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Serialize;

use crate::config::{DomainEntry, GlobalConfig, RepoConfig, expand_tilde};
use crate::manifest::Manifest;
use crate::parse::parse_engram;

/// One domain's routing entry.
#[derive(Debug, Clone, Serialize)]
pub struct PromptDomain {
    /// The domain name.
    pub name: String,
    /// Routing bullets: `## When to Use`, falling back to `## Scope`, or a
    /// placeholder when the MANIFEST could not be read.
    pub bullets: Vec<String>,
    /// Whether this domain was named in the workspace's repo-local
    /// `preferred_domains`.
    pub preferred: bool,
    /// Whether this domain takes no write from whoever the block is for: its
    /// MANIFEST says `read_only: on` (a file domain reads that from disk here),
    /// or the engine marked it for the caller (a virtual domain's lock, a
    /// viewer's role, a domain off the caller's write list). The routing line
    /// then says "(read-only)".
    pub read_only: bool,
    /// Open reflect items in this domain's Reflection, as the running
    /// instance counted them; 0 when unknown. The routing line then names
    /// the Reflection ([`annotate_reflection`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub reflect_open: u64,
    /// A few words on what the domain holds, for the compact domain line the
    /// MCP instructions fall back to when the full routing lines do not fit:
    /// the first sentence of the MANIFEST's first `## Scope` bullet. Core
    /// leaves it `None` for a virtual or a mounted domain; the engine fills it
    /// from its cache or from the mount. `None` (no Scope section either)
    /// falls back to the first routing bullet. Only the compact line renders
    /// it, and the routing model sends it to clients.
    #[serde(skip)]
    pub hint: Option<String>,
}

/// Whether a count is zero, for `skip_serializing_if`.
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Name the open reflect items counted on each domain's routing line.
/// Separate from [`generate_prompt`], whose output stays a pure function of
/// config and MANIFESTs. Only a domain `counts` names is touched: a mounted
/// row carries its server's count and keeps it.
pub fn annotate_reflection(output: &mut PromptOutput, counts: &BTreeMap<String, u64>) {
    for domain in &mut output.domains {
        if let Some(n) = counts.get(&domain.name) {
            domain.reflect_open = *n;
        }
    }
}

/// The result of building a routing prompt for a workspace.
#[derive(Debug, Clone)]
pub struct PromptOutput {
    /// The workspace path the prompt was built for.
    pub workspace: PathBuf,
    /// Domains in routing order: preferred domains first, then the rest in
    /// registry order.
    pub domains: Vec<PromptDomain>,
    /// Non-fatal problems (an unreadable or unparseable MANIFEST) meant for
    /// stderr, never a crash.
    pub warnings: Vec<String>,
    /// Whether the deployment serves the content API read-only. In the
    /// read-only variant the behavior block drops the write-tools line and
    /// states the knowledge is curated externally. Seeded from
    /// `service.read_only`; a `--read-only` flag can force it on.
    pub read_only: bool,
    /// Whether the MCP instructions ([`render_instructions`]) tell the agent
    /// to read the `skills` tool first ([`SKILLS_HINT`]). True when built; the
    /// engine clears it when `skills.serve` is off, since the tool is then not
    /// listed. The session-hook block ([`render_text`]) never carries the
    /// sentence.
    pub skills_tool: bool,
    /// Bytes the caller appends after the rendered MCP instructions, which
    /// [`render_instructions`] keeps free inside [`INSTRUCTIONS_BUDGET`]: the
    /// length of [`TOON_INSTRUCTIONS_NOTE`] while TOON responses are on, else
    /// 0. The engine sets it with the same check the service uses to append
    /// the note, so the two cannot disagree.
    pub reserved_bytes: usize,
    /// The connected servers this machine works in besides itself, by the
    /// names `crystalline connect` gave them, in connect order. Empty on a
    /// machine with none, and for every caller but this machine's owner:
    /// which servers it is connected to is the owner's business. The MCP
    /// instructions name them as places ([`render_instructions`]).
    pub places: Vec<String>,
}

/// Build the routing prompt for a workspace: apply `prompt.rules`
/// include/exclude glob filters, then a repo-local `preferred_domains`
/// reorder, then read each included domain's MANIFEST.
///
/// A file domain's routing bullets come from its `MANIFEST.md` on disk, kept
/// fast and dependency-free. A virtual domain has no disk root, so the caller
/// (which may reach a running daemon or the store) supplies its bullets in
/// `virtual_bullets`, keyed by domain name; this crate never touches a database.
/// The determinism contract holds: identical config plus identical MANIFEST
/// content (disk and supplied) render byte-identical output.
pub fn generate_prompt(
    global: &GlobalConfig,
    workspace: &Path,
    virtual_bullets: &BTreeMap<String, Vec<String>>,
) -> PromptOutput {
    let included = included_domain_names(global, workspace);
    let repo_cfg = load_repo_config(workspace);
    let preferred: Vec<String> = repo_cfg.map(|c| c.preferred_domains).unwrap_or_default();

    let mut ordered: Vec<&str> = Vec::new();
    for name in &preferred {
        if included.contains(name)
            && global.domains.contains_key(name)
            && !ordered.contains(&name.as_str())
        {
            ordered.push(name.as_str());
        }
    }
    for name in global.domains.keys() {
        if included.contains(name) && !ordered.contains(&name.as_str()) {
            ordered.push(name.as_str());
        }
    }

    let mut domains = Vec::with_capacity(ordered.len());
    let mut warnings = Vec::new();
    for name in ordered {
        let entry = &global.domains[name];
        let is_preferred = preferred.iter().any(|p| p == name);
        let facts = row_facts(name, entry, virtual_bullets);
        if let Some(w) = facts.warning {
            warnings.push(w);
        }
        domains.push(PromptDomain {
            name: name.to_string(),
            bullets: facts.bullets,
            preferred: is_preferred,
            read_only: facts.read_only,
            reflect_open: 0,
            hint: facts.hint,
        });
    }

    PromptOutput {
        workspace: workspace.to_path_buf(),
        domains,
        warnings,
        read_only: global.read_only(),
        skills_tool: true,
        reserved_bytes: 0,
        places: Vec::new(),
    }
}

/// Keep only the named domains in a built prompt, in the order they are already
/// in.
///
/// Separate from [`generate_prompt`] rather than a parameter of it because the
/// order is the thing being preserved: the preference reorder and the registry
/// order have already been applied, and a filter that rebuilt the list could
/// only get that order wrong. An empty `names` changes nothing, so a caller
/// with no flag passes its empty vector straight through.
///
/// Validation belongs to the caller: this crate knows nothing about how to
/// tell somebody which domains their machine has registered.
pub fn restrict_to_domains(output: &mut PromptOutput, names: &[String]) {
    if names.is_empty() {
        return;
    }
    output
        .domains
        .retain(|d| names.iter().any(|n| n == &d.name));
}

/// Build the routing prompt with no workspace context: every registered
/// domain in config order, unfiltered. This is the shape the MCP
/// `instructions` channel wants, where a server serves one index to every
/// connecting agent and there is no workspace path to scope by. So
/// `prompt.rules` path-glob filters never apply (there is nothing to match a
/// glob against) and no domain is ever marked `preferred` (a repo-local
/// `preferred_domains` reorder needs a workspace too); `workspace` is left
/// empty and `read_only` is seeded from `service.read_only`.
///
/// Bullet sourcing is identical to [`generate_prompt`]: a file domain reads
/// its `MANIFEST.md` from disk, a virtual domain takes the caller-supplied
/// `virtual_bullets` keyed by domain name, and a missing or empty set gets the
/// same placeholder line and warning. The determinism contract holds.
pub fn generate_prompt_unscoped(
    global: &GlobalConfig,
    virtual_bullets: &BTreeMap<String, Vec<String>>,
) -> PromptOutput {
    let mut domains = Vec::with_capacity(global.domains.len());
    let mut warnings = Vec::new();
    // Sorted by name, case-insensitively, the same comparison the domain
    // listing applies. The config map preserves registration order, which is
    // meaningless to a reader; more to the point, the onboarding block served
    // at session start and the same index re-fetched mid-session through
    // `list_domains` are two views of one thing and must not disagree about
    // the order they present it in.
    let mut registered: Vec<_> = global.domains.iter().collect();
    registered.sort_by_cached_key(|(name, _)| (name.to_lowercase(), (*name).clone()));
    for (name, entry) in registered {
        let facts = row_facts(name, entry, virtual_bullets);
        if let Some(w) = facts.warning {
            warnings.push(w);
        }
        domains.push(PromptDomain {
            name: name.clone(),
            bullets: facts.bullets,
            preferred: false,
            read_only: facts.read_only,
            reflect_open: 0,
            hint: facts.hint,
        });
    }

    PromptOutput {
        workspace: PathBuf::new(),
        domains,
        warnings,
        read_only: global.read_only(),
        skills_tool: true,
        reserved_bytes: 0,
        places: Vec::new(),
    }
}

/// What one registered domain contributes to a routing block.
struct RowFacts {
    /// The routing bullets, or a placeholder.
    bullets: Vec<String>,
    /// A problem with the MANIFEST, for stderr.
    warning: Option<String>,
    /// Whether the MANIFEST says `read_only: on`.
    read_only: bool,
    /// The compact-line hint, see [`PromptDomain::hint`].
    hint: Option<String>,
}

/// The routing facts of one registered domain: a virtual one takes the
/// bullets it was supplied (and has no hint here), a folder one reads its
/// MANIFEST.
fn row_facts(
    name: &str,
    entry: &DomainEntry,
    virtual_bullets: &BTreeMap<String, Vec<String>>,
) -> RowFacts {
    let virtual_row = || {
        let (bullets, warning) = virtual_routing_bullets(name, virtual_bullets.get(name));
        RowFacts {
            bullets,
            warning,
            read_only: false,
            hint: None,
        }
    };
    if entry.is_virtual() {
        return virtual_row();
    }
    match &entry.path {
        Some(path) => load_routing_facts(name, path),
        None => virtual_row(),
    }
}

/// Routing bullets for a virtual domain, supplied by the caller from the
/// database. An absent or empty set gets a placeholder line and a warning,
/// mirroring the missing-MANIFEST path for file domains.
fn virtual_routing_bullets(
    name: &str,
    supplied: Option<&Vec<String>>,
) -> (Vec<String>, Option<String>) {
    match supplied {
        Some(bullets) if !bullets.is_empty() => (bullets.clone(), None),
        _ => (
            vec![placeholder(
                "add `## When to Use` or `## Scope` bullets to the virtual MANIFEST",
            )],
            Some(format!(
                "domain `{name}`: virtual MANIFEST has no Scope or When to Use bullets"
            )),
        ),
    }
}

fn included_domain_names(global: &GlobalConfig, workspace: &Path) -> BTreeSet<String> {
    included_domain_names_among(global, workspace, &[])
}

/// The names `prompt.rules` keeps for `workspace`, out of the registered
/// domains plus `extra`: the domains a connected server lends this machine,
/// which a rule names by their local name like any other. With no rule that
/// matches, every name is kept, so a block with no rules is unchanged.
pub fn included_domain_names_among(
    global: &GlobalConfig,
    workspace: &Path,
    extra: &[String],
) -> BTreeSet<String> {
    let mut all: BTreeSet<String> = global.domains.keys().cloned().collect();
    all.extend(extra.iter().cloned());
    let Some(prompt_cfg) = &global.prompt else {
        return all;
    };
    if prompt_cfg.rules.is_empty() {
        return all;
    }

    // Rule keys are absolute patterns (or `~/`), so a relative workspace (the
    // default `.`, or `--workspace .`) is made absolute first or it would match
    // nothing but a bare `**`. `absolute` rather than `canonicalize`: it works
    // on a path that does not exist, and on Windows it never returns the
    // `\\?\` verbatim form that no pattern is written in.
    let workspace = std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_path_buf());

    let mut included: BTreeSet<String> = BTreeSet::new();
    let mut excluded: BTreeSet<String> = BTreeSet::new();
    let mut any_matched = false;

    for (glob_key, rule) in &prompt_cfg.rules {
        let Some(matcher) = rule_matcher(&expand_tilde(glob_key).to_string_lossy()) else {
            continue;
        };
        if !matcher.is_match(&workspace) {
            continue;
        }
        any_matched = true;
        if let Some(inc) = &rule.include {
            included.extend(inc.iter().filter(|d| all.contains(*d)).cloned());
        }
        if let Some(exc) = &rule.exclude {
            excluded.extend(exc.iter().cloned());
        }
    }

    if !any_matched {
        return all;
    }
    let base = if included.is_empty() { all } else { included };
    base.difference(&excluded).cloned().collect()
}

/// The matcher for one `prompt.rules` key. A key ending in `/**` also matches
/// the folder itself: globset compiles `a/**` to `a/.*`, which leaves out `a`,
/// and a session started in the repository root is exactly the one a
/// `~/work/website/**` rule is written for. A bare `**` has no folder part and
/// is compiled as it is. `None` for a key that is not a valid glob, which is
/// skipped the way it always was.
fn rule_matcher(pattern: &str) -> Option<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    builder.add(Glob::new(pattern).ok()?);
    if let Some(folder) = pattern.strip_suffix("/**")
        && !folder.is_empty()
    {
        builder.add(Glob::new(folder).ok()?);
    }
    builder.build().ok()
}

fn load_repo_config(workspace: &Path) -> Option<RepoConfig> {
    let path = workspace.join(".crystalline.yaml");
    crate::config::load_yaml(&path).ok()
}

fn load_routing_facts(name: &str, path: &Path) -> RowFacts {
    let resolved = expand_tilde(&path.to_string_lossy());
    let manifest_path = resolved.join("MANIFEST.md");
    let unreadable = |bullet: &str, warning: String| RowFacts {
        bullets: vec![placeholder(bullet)],
        warning: Some(warning),
        read_only: false,
        hint: None,
    };
    match std::fs::read_to_string(&manifest_path) {
        Ok(source) => match parse_engram(&source) {
            Ok(engram) => {
                let manifest = Manifest::from_engram(&engram, &source);
                let bullets = manifest.routing_bullets().to_vec();
                let read_only = manifest.read_only().is_on();
                let hint = scope_hint(&manifest);
                if bullets.is_empty() {
                    RowFacts {
                        bullets: vec![placeholder(
                            "add `## When to Use` or `## Scope` bullets to MANIFEST.md",
                        )],
                        warning: Some(format!(
                            "domain `{name}`: MANIFEST.md at {} has no Scope or When to Use bullets",
                            manifest_path.display()
                        )),
                        read_only,
                        hint,
                    }
                } else {
                    RowFacts {
                        bullets,
                        warning: None,
                        read_only,
                        hint,
                    }
                }
            }
            Err(e) => unreadable(
                "MANIFEST.md could not be parsed",
                format!(
                    "domain `{name}`: MANIFEST.md at {} could not be parsed: {e}",
                    manifest_path.display()
                ),
            ),
        },
        Err(e) => unreadable(
            "MANIFEST.md is missing or unreadable",
            format!(
                "domain `{name}`: MANIFEST.md is missing or unreadable at {}: {e}",
                manifest_path.display()
            ),
        ),
    }
}

/// A domain's [`PromptDomain::hint`]: the first sentence of its MANIFEST's
/// first `## Scope` bullet, `None` when it has no Scope. One rule for a file
/// domain read here and a virtual domain the engine reads from its store.
pub fn scope_hint(manifest: &Manifest) -> Option<String> {
    manifest.scope().first().and_then(|b| first_sentence(b))
}

/// The first sentence of a Scope bullet, without its closing full stop:
/// the text up to the first `. `, `! ` or `? `, where a `. ` after a common
/// abbreviation (`e.g.`, `i.e.`, `etc.`, `vs.`) does not end the sentence,
/// in any case and also behind an opening bracket or quote (`(e.g. x`).
/// `None` when nothing is left.
fn first_sentence(bullet: &str) -> Option<String> {
    let bullet = bullet.trim();
    let ends_sentence = |at: usize| {
        let word = bullet[..at]
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or("")
            .trim_start_matches(OPENERS);
        !ABBREVIATIONS.contains(&word.to_lowercase().as_str())
    };
    let end = [". ", "! ", "? "]
        .iter()
        .filter_map(|stop| {
            bullet
                .match_indices(stop)
                .map(|(at, _)| at)
                .find(|&at| !stop.starts_with('.') || ends_sentence(at))
        })
        .min()
        .unwrap_or(bullet.len());
    let sentence = trim_closers(&bullet[..end], &['.', '!', '?']).trim();
    (!sentence.is_empty()).then(|| sentence.to_string())
}

/// The abbreviations (without their last full stop) after which a `. ` does
/// not end a sentence.
const ABBREVIATIONS: [&str; 4] = ["e.g", "i.e", "etc", "vs"];

/// What may open a word before an abbreviation: `(e.g.`, `"etc.`.
const OPENERS: [char; 5] = ['(', '[', '{', '"', '\''];

/// `text` without the `closers` at its end, except that the full stop of a
/// known abbreviation stays: "Tools, etc." keeps its stop, "Tools." loses it.
fn trim_closers<'a>(text: &'a str, closers: &[char]) -> &'a str {
    let bare = text.trim_end_matches(closers);
    if text[bare.len()..].starts_with('.') {
        let word = bare
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or("")
            .trim_start_matches(OPENERS);
        if ABBREVIATIONS.contains(&word.to_lowercase().as_str()) {
            return &text[..bare.len() + 1];
        }
    }
    bare
}

/// How every placeholder routing line begins.
const PLACEHOLDER_OPEN: &str = "(routing information unavailable";

fn placeholder(reason: &str) -> String {
    format!("{PLACEHOLDER_OPEN}: {reason})")
}

/// Render the "CRYSTALLINE KNOWLEDGE ROUTING" onboarding block: an intro
/// binding the block to the crystalline MCP server, one routing line per
/// domain joining its bullets with `; `, then the behavior rules naming the
/// exact tool an agent should reach for (`search_engrams`, `write_engram`
/// and the rest) so it never has to guess which server or tool a rule
/// refers to.
pub fn render_text(output: &PromptOutput) -> String {
    let mut out = String::new();
    out.push_str(ROUTING_HEADER);
    out.push_str(
        "You are being onboarded to the knowledge accumulated in this workspace. It is served by the crystalline MCP server; these instructions govern its tools (your harness may prefix tool names, for example mcp__crystalline__search_engrams). The domains below are registered and ready to use; route searches and reads through them instead of starting from zero.\n\n",
    );
    render_routing_body(
        output,
        usize::MAX,
        "(no domains are registered for this workspace)",
        &mut out,
    );
    out
}

/// Render the shared body of an onboarding block: one routing line per domain
/// (bullets joined with `; `, capped at `bullet_cap`), then the fixed Behavior
/// rules naming the exact tools an agent reaches for. `empty_line` is the
/// message emitted in place of the domain lines when no domain is registered,
/// the one place the workspace-scoped `render_text` and the workspace-free
/// `render_instructions` word things differently.
///
/// This is the CLI `prompt system` order (domains, then Behavior); the MCP
/// `instructions` channel puts the Behavior block first, see
/// [`render_instructions`]. Both share the same two halves so the rules can
/// never drift between them.
fn render_routing_body(
    output: &PromptOutput,
    bullet_cap: usize,
    empty_line: &str,
    out: &mut String,
) {
    render_domain_lines(output, bullet_cap, empty_line, out);
    out.push('\n');
    render_behavior_block(output, false, out);
}

/// One routing line per domain, bullets joined with `; ` and capped at
/// `bullet_cap`; `empty_line` stands in when no domain is registered. A
/// `bullet_cap` of [`usize::MAX`] shows every bullet (the CLI `prompt system`
/// path), a small cap trims the routing lines for the token-lean MCP
/// `instructions` channel. The caller adds any separating blank line.
fn render_domain_lines(
    output: &PromptOutput,
    bullet_cap: usize,
    empty_line: &str,
    out: &mut String,
) {
    if output.domains.is_empty() {
        out.push_str(empty_line);
        out.push('\n');
        return;
    }
    for d in &output.domains {
        let label = domain_label(d);
        let bullets = d
            .bullets
            .iter()
            .take(bullet_cap)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        let reflection = match d.reflect_open {
            0 => String::new(),
            1 => " (Reflection: 1 open item - call reflect)".to_string(),
            n => format!(" (Reflection: {n} open items - call reflect)"),
        };
        let _ = writeln!(out, "- {label}: {bullets}{reflection}");
    }
}

/// A domain's name with its `(preferred)` and `(read-only)` markers, as every
/// rendering of a domain line starts.
fn domain_label(d: &PromptDomain) -> String {
    let mut label = d.name.clone();
    if d.preferred {
        label.push_str(" (preferred)");
    }
    if d.read_only {
        label.push_str(" (read-only)");
    }
    label
}

/// The fixed `Behavior:` block, shared by both renderers: it drops the
/// write-tools line in read-only mode, so neither caller has to restate the
/// rules. The hook block's last rule points at `list_domains
/// include_routing=true` as the mid-session re-fetch. `budgeted` is the MCP
/// `instructions` channel, held to [`INSTRUCTIONS_BUDGET`]: it leaves out
/// [`TENTATIVE_BULLET`] and the re-fetch clause of the last rule (see
/// [`REFETCH_CLAUSE`]), which would cost the domain lines their room. Every
/// other rule is the same in both.
fn render_behavior_block(output: &PromptOutput, budgeted: bool, out: &mut String) {
    out.push_str("Behavior:\n");
    for bullet in behavior_bullets(output.read_only) {
        if budgeted && bullet == TENTATIVE_BULLET {
            continue;
        }
        if budgeted && let Some(head) = bullet.strip_suffix(REFETCH_CLAUSE) {
            let _ = writeln!(out, "- {head}.");
            continue;
        }
        let _ = writeln!(out, "- {bullet}");
    }
}

/// The end of the last behavior rule: where the index is re-fetched. The
/// budgeted MCP instructions leave it out, because their intro already says
/// that `list_domains` with `include_routing=true` returns the index and its
/// behavior rules at any time, and the bytes buy the domain hints their words.
/// The hook block and the `list_domains` behavior list keep it.
const REFETCH_CLAUSE: &str =
    "; list_domains with include_routing=true re-fetches the index mid-session.";

/// The behavior rule on tentative knowledge, in short. It is in the hook
/// block ([`render_text`]) and in the `list_domains` behavior list, never in
/// the MCP `instructions` ([`render_instructions`]): there its bytes would
/// cost the domain lines their room even for a registry of two domains. The
/// full rule, with observations and what to write when building on it, is in
/// the routing and intelligence skills.
pub const TENTATIVE_BULLET: &str = "Status draft, proposed, idea, poc or open is tentative: name it so and let your person choose.";

/// The behavior rules an agent follows when working with this server's tools,
/// one string per rule, without the leading `- ` and without a trailing
/// newline. The read-only set drops the four content-mutating tools this block
/// names and the capture language; the read-write set names them. Four rather
/// than every write verb on the surface: `split_engram` is taught by the skills
/// rather than here, so the routing block stays inside its truncation budget.
///
/// The first two rules say *when* to search and everything under them says
/// *how*, which is why they open the block in both variants: a block that only
/// routed a search left the agent to decide on its own whether a question was
/// worth one, and the answer in practice was too rarely. The first rule names
/// research, compare, evaluate and recommend questions and any answer from
/// memory or a web search: scoped to "this project's past decisions, its
/// people, its systems", it let an agent in a client without a session hook
/// answer those from memory or the web, although Crystalline held an earlier
/// answer or the person's own preference. These first two rules are the two
/// lines that must survive a truncating client, so they come first and are
/// never trimmed; the rules below them absorbed the budget instead, which is
/// why the narrow and broad routing rule is one line rather than two.
///
/// This is the single source of the rule set: `render_routing_body` renders
/// it as the Behavior block of both onboarding renderers, and the MCP
/// `list_domains` response returns it verbatim for remote clients that never
/// see the initialize instructions. Both paths therefore teach the same rules
/// and the set can never drift between them, with two deliberate exceptions:
/// the budgeted MCP `instructions` leave out [`TENTATIVE_BULLET`] and end the
/// last rule before its re-fetch clause.
pub fn behavior_bullets(read_only: bool) -> Vec<String> {
    let mut bullets = vec![
        "Search before you answer: run search_engrams before any answer from memory or a web search, also for research, compare, evaluate and recommend questions; Crystalline may already hold an earlier answer, a decision or your person's own preference."
            .to_string(),
        "Search before you start: a task begins with search_engrams on its subject, so what an earlier session learned shapes the work instead of being rediscovered after the fact."
            .to_string(),
        "Narrow question: search_engrams with domains=[that domain]; broad or unclear: no domains sweeps them all."
            .to_string(),
    ];
    if read_only {
        // Read-only variant: no write-tools line and no capture language; the
        // knowledge is maintained outside this deployment.
        bullets.push(
            "This deployment's knowledge is read-only and curated externally; search and read to learn, never try to capture or change anything."
                .to_string(),
        );
    } else {
        bullets.push(
            "write_engram, edit_engram, move_engram and delete_engram always need an explicit domain."
                .to_string(),
        );
        bullets.push(
            "Pass write_engram a folder from the domain's layout: a topic prefix build_context can glob, a subfolder once a topic clusters, the root for singletons."
                .to_string(),
        );
        bullets.push(
            "Check vocabulary for tags and categories in use before inventing one.".to_string(),
        );
        bullets.push(
            "Salience (0-10) lifts an engram in search: set it at write time on exceptionally valuable knowledge, raise it when one proves key."
                .to_string(),
        );
    }
    bullets.push(
        "build_context on a crystalline:// anchor gathers knowledge around a task.".to_string(),
    );
    bullets.push(TENTATIVE_BULLET.to_string());
    bullets.push(
        "Read a MANIFEST with read_engram only when the routing line is not enough; list_domains with include_routing=true re-fetches the index mid-session."
            .to_string(),
    );
    bullets
}

/// The size the served `instructions` must stay inside, in bytes: the
/// rendered block plus whatever the service appends after it
/// ([`PromptOutput::reserved_bytes`], the [`TOON_INSTRUCTIONS_NOTE`] while
/// TOON responses are on).
///
/// Claude Code's tool-search mode (on by default once a session's MCP tool
/// descriptions grow past roughly a tenth of the context window) loads only
/// tool names plus each server's initialize `instructions` at session start
/// and truncates those instructions at about 2KB. Anything past the cut never
/// reaches the model. 1990 keeps the whole served text, note included, under
/// that 2048-byte cut with some headroom for a client that measures slightly
/// differently. Until 0.38.0 the budget was 1900 for the block alone and the
/// note was added on top, so the served text passed the cut.
///
/// [`render_instructions`]'s last tier has nothing smaller to fall back to:
/// the full head, a count line and the note must fit on their own, and a test
/// pins that for a three-digit count.
pub const INSTRUCTIONS_BUDGET: usize = 1990;

/// Appended by the service after every MCP `instructions` variant while TOON
/// responses are on, so a client model reads list results as structured data
/// rather than prose. It is part of [`INSTRUCTIONS_BUDGET`], so it is kept
/// short.
pub const TOON_INSTRUCTIONS_NOTE: &str = "\n\nList results are TOON: indentation nests objects, `name[N]{a,b}:` heads N rows of comma-separated a,b values, and tags join with commas.";

/// Render the onboarding block for the MCP `instructions` channel: the same
/// "CRYSTALLINE KNOWLEDGE ROUTING" header and shared Behavior rules as
/// [`render_text`], but with a workspace-free intro, the Behavior block hoisted
/// above the domain lines and each domain's routing line capped at three
/// bullets to stay token-lean on every connect.
///
/// This is the block a server hands the model at initialize, so the intro
/// frames the tools as this server's own (the harness may prefix their names)
/// rather than assuming a workspace context: there is no workspace over MCP, so
/// `prompt.rules` and `preferred_domains` never shaped this output. Both intros
/// are compressed so that the first 512 bytes of the rendered block stand on
/// their own: a client that truncates the instructions still reads what
/// Crystalline is, that searching these domains comes before answering from
/// memory and that `list_domains` with `include_routing=true` re-fetches the
/// whole index and its behavior rules at any time. The read-write intro adds
/// the write and refine language and the search-before-you-write rule; the
/// read-only intro states the knowledge is curated and drops both. The Behavior
/// block then handles read-only tool dropping; it leaves the re-fetch rule to
/// the intro.
///
/// Order and degradation both serve [`INSTRUCTIONS_BUDGET`]. Header, intro and
/// Behavior block are fixed-size and universally applicable, so they come
/// first and are never degraded; the domain lines are the variable part and
/// every one of them is re-fetchable with a single `list_domains
/// include_routing=true` call, so a client that truncates the tail only ever
/// loses re-fetchable content. When the full render would still exceed the
/// budget the domain lines degrade in three deterministic steps: first every
/// routing line drops to one bullet, then the list becomes one compact line of
/// every name with the first words of its Scope hint (else of its routing
/// line), cut to fit (words go before names), and only when even the bare
/// names do not fit does it collapse to a single count line pointing at the
/// same re-fetch call. The names matter more than their room suggests: a model
/// that sees only a count cannot tell that a question belongs in a domain, so
/// it answers from memory or goes to the web instead of searching. Degradation
/// is a pure function of the rendered sizes, so the determinism contract holds
/// and the cost is a few renders of the same small strings.
pub fn render_instructions(output: &PromptOutput) -> String {
    let head = instructions_head(output);
    let budget = INSTRUCTIONS_BUDGET.saturating_sub(output.reserved_bytes);

    // Tier 1: every routing line, up to three bullets each.
    let mut full = head.clone();
    render_domain_lines(output, 3, "(no domains are registered yet)", &mut full);
    if full.len() <= budget {
        return full;
    }

    // Tier 2: one bullet per domain, still one line per domain.
    let mut lean = head.clone();
    render_domain_lines(output, 1, "(no domains are registered yet)", &mut lean);
    if lean.len() <= budget {
        return lean;
    }

    // Tier 3: one compact line of names, each with the first words of its
    // Scope hint (else of its routing line), cut to fit.
    let room = budget.saturating_sub(head.len());
    if let Some(line) = compact_domain_line(output, room) {
        let mut compact = head;
        compact.push_str(&line);
        compact.push('\n');
        return compact;
    }

    // Tier 4: a single count line; the index itself is one tool call away.
    let mut counted = head;
    push_count_line(output, &mut counted);
    counted
}

/// The one compact line that stands in for the domain lines when not even one
/// bullet per domain fits: every domain name, in the order the full list uses,
/// each with the first words of its [`PromptDomain::hint`] (the first Scope
/// sentence, else the first routing bullet), joined with `; `
/// (`kestrel: Kestrel Labs engineering; personal: My own preferences`). The
/// `(preferred)` and `(read-only)` markers stay with their name; the
/// Reflection count does not.
///
/// `room` is the bytes left for the line and its newline. Every domain keeps
/// the same number of leading words, the largest number that fits, so words
/// are dropped before any name is; a cut hint does not end on a filler word
/// or on punctuation ([`cut_hint`]), an uncut one not on [`HINT_CLOSERS`]
/// (the full stop of an abbreviation such as `etc.` stays), and a `; ` inside
/// a hint becomes `, `.
/// Words are whole, so a multibyte MANIFEST is never cut inside a character.
/// `None` when even the bare names do not fit, which leaves the count line.
fn compact_domain_line(output: &PromptOutput, room: usize) -> Option<String> {
    // A `; ` inside a hint would read as the separator between two domains.
    let texts: Vec<String> = output
        .domains
        .iter()
        .map(|d| {
            d.hint
                .as_ref()
                .or(d
                    .bullets
                    .first()
                    .filter(|b| !b.starts_with(PLACEHOLDER_OPEN)))
                .map(|b| b.replace("; ", ", "))
                .unwrap_or_default()
        })
        .collect();
    let words: Vec<Vec<&str>> = texts
        .iter()
        .map(|t| t.split_whitespace().collect())
        .collect();
    let longest = words.iter().map(Vec::len).max().unwrap_or(0);
    let render = |keep: usize| -> String {
        let parts: Vec<String> = output
            .domains
            .iter()
            .zip(&words)
            .map(|(d, w)| {
                let label = domain_label(d);
                let hint = if keep < w.len() {
                    cut_hint(&w[..keep])
                } else {
                    trim_closers(&w.join(" "), &HINT_CLOSERS)
                        .trim_end()
                        .to_string()
                };
                if hint.is_empty() {
                    label
                } else {
                    format!("{label}: {hint}")
                }
            })
            .collect();
        parts.join("; ")
    };
    (0..=longest)
        .rev()
        .map(render)
        .find(|line| line.len() < room)
}

/// The punctuation a compact hint never ends on, cut or not: it would read as,
/// or double, the `; ` between two domains.
const HINT_CLOSERS: [char; 4] = [',', ';', ':', '.'];

/// The first words of a hint that was cut, so that it does not end on a filler
/// word ("Kestrel Labs engineering: the") or on a colon, comma, semicolon or
/// full stop.
fn cut_hint(words: &[&str]) -> String {
    const FILLERS: [&str; 14] = [
        "the", "a", "an", "of", "on", "in", "to", "for", "and", "or", "i", "my", "with", "from",
    ];
    let mut kept: Vec<&str> = words.to_vec();
    while let Some(last) = kept.pop() {
        let bare = trim_closers(last, &HINT_CLOSERS);
        if bare.is_empty() || FILLERS.contains(&bare.to_lowercase().as_str()) {
            continue;
        }
        kept.push(bare);
        break;
    }
    kept.join(" ")
}

/// The fixed half of [`render_instructions`]: header, intro, the Behavior
/// block and the `Domains:` label the variable half hangs under. Shared so the
/// two renderers below cannot grow an intro or a rule the other lacks.
fn instructions_head(output: &PromptOutput) -> String {
    let mut head = String::new();
    head.push_str(ROUTING_HEADER);
    if output.read_only {
        head.push_str(
            "Crystalline is your crystallized intelligence across sessions: the domains below hold curated knowledge as engrams you search and read (your harness may prefix tool names, for example mcp__crystalline__search_engrams). Search them before answering from memory; list_domains with include_routing=true returns this index and its behavior rules at any time.\n\n",
        );
    } else {
        head.push_str(
            "Crystalline is your crystallized intelligence across sessions: the domains below hold knowledge as engrams you read, write and refine (your harness may prefix tool names, for example mcp__crystalline__search_engrams). Search them before answering from memory and before writing; list_domains with include_routing=true returns this index and its behavior rules at any time.\n\n",
        );
    }
    if output.skills_tool {
        head.push_str(SKILLS_HINT);
        head.push_str("\n\n");
    }
    render_behavior_block(output, true, &mut head);
    head.push('\n');
    if let Some(line) = places_line(&output.places) {
        head.push_str(&line);
        head.push_str("\n\n");
    }
    head.push_str("Domains:\n");
    head
}

/// The line that names the places a person works in: this machine and each
/// connected server by its name. `None` on a machine with none.
fn places_line(places: &[String]) -> Option<String> {
    let (last, rest) = places.split_last()?;
    let (noun, names) = if rest.is_empty() {
        ("server", last.clone())
    } else {
        ("servers", format!("{} and {last}", rest.join(", ")))
    };
    Some(format!(
        "Places: this machine and the connected {noun} {names}. A domain from a server says where it lives (list_domains names its source); add_domain and configure take server to act on one."
    ))
}

/// The sentence the MCP instructions carry between the intro and the
/// Behavior block when [`PromptOutput::skills_tool`] is set: read the
/// `skills` tool before the first task.
///
/// It exists for a harness that has no skill folder Crystalline can write
/// into, Claude Desktop first: the served playbooks are always this binary's
/// own, so such a harness gets the current skill text with every upgrade even
/// when no skill was uploaded. The `skills` tool's description alone would
/// not do it (a tool only its own description points to was never called on
/// the evolve benchmark), which is why it is in the routing text.
///
/// Only the full instruction variants carry it. A harness with Crystalline's
/// session hook gets the minimal or the conditional pointer instead, and its
/// hook block ([`render_text`]) and [`behavior_bullets`] leave it out: that
/// harness has the skills as files.
pub const SKILLS_HINT: &str = "Before your first Crystalline task, call the skills tool: no arguments lists them, name reads one.";

/// The single line that stands in for the domain list: how many are
/// registered, and the one call that returns them: [`render_instructions`]'s
/// last tier.
fn push_count_line(output: &PromptOutput, out: &mut String) {
    let n = output.domains.len();
    let noun = if n == 1 { "domain" } else { "domains" };
    let _ = writeln!(
        out,
        "{n} {noun} registered; list_domains with include_routing=true returns the full index and its behavior rules."
    );
}

/// Render the minimal `instructions` variant: the same "CRYSTALLINE KNOWLEDGE
/// ROUTING" header [`render_instructions`] opens with, plus one sentence
/// pointing at the call that returns the whole index and its behavior rules.
///
/// This is what a server hands a client that has already been onboarded by
/// something else on the same machine: a locally installed harness runs
/// Crystalline's own session hook, which delivers the full routing block at
/// session start, and a resumed session still carries that block in its
/// transcript. Repeating it in the initialize instructions would spend roughly
/// 475 tokens restating what the model has already read, so this variant keeps
/// only the header (which names what the server is) and the re-fetch pointer
/// (which makes the full block one tool call away at any time).
///
/// It takes no arguments and reads nothing: the output is a fixed string, so
/// the determinism contract [`render_instructions`] holds itself to is trivial
/// here, and there is no domain content that could go stale.
pub fn render_minimal_instructions() -> String {
    format!("{ROUTING_HEADER}{MINIMAL_INSTRUCTIONS_POINTER}\n")
}

/// Render the conditional minimal `instructions` variant: the same header
/// plus one sentence that tells the agent to fetch the routing block when it
/// is not already in its context.
///
/// This is what a server hands a harness whose session hook is installed but
/// whose onboarding has not been verified by a live check. The hook probably
/// delivered the full block, so repeating it would spend the tokens twice, but
/// nothing has confirmed that this harness loads hook output, so the sentence
/// [`render_minimal_instructions`] carries ("your session hook has already
/// delivered its full routing block") would claim what is not known. The
/// conditional sentence keeps the block one tool call away either way.
///
/// Like the minimal variant it takes no arguments and reads nothing.
pub fn render_conditional_minimal_instructions() -> String {
    format!("{ROUTING_HEADER}{CONDITIONAL_INSTRUCTIONS_POINTER}\n")
}

/// The header every instruction variant opens with, so they can never drift.
const ROUTING_HEADER: &str = "CRYSTALLINE KNOWLEDGE ROUTING\n\n";

/// The one sentence [`render_minimal_instructions`] carries under the header.
const MINIMAL_INSTRUCTIONS_POINTER: &str = "Crystalline is your crystallized intelligence across sessions and your session hook has already delivered its full routing block; call list_domains with include_routing=true to fetch the domain index and its behavior rules again at any time.";

/// The one sentence [`render_conditional_minimal_instructions`] carries under
/// the header.
const CONDITIONAL_INSTRUCTIONS_POINTER: &str = "Crystalline is your crystallized intelligence across sessions. If the Crystalline knowledge routing block is not already in your context, call list_domains with include_routing=true to fetch the domain index and its behavior rules.";

/// The paste-able custom-instructions snippet for remote clients whose harness
/// runs no session hooks and never shows the model a server's initialize
/// instructions: a standing instruction that points the agent at the one tool
/// call which onboards it.
///
/// It is deliberately static and content-free - it names no domain, no count
/// and no setting - so it can never go stale in a place Crystalline cannot
/// update. All dynamic routing comes from the `list_domains` call it points at.
pub const CONNECTOR_SNIPPET: &str = "This environment includes Crystalline, your crystallized intelligence across sessions, over MCP. At the start of every session call its list_domains tool with include_routing set to true; the result is your onboarding: one routing line per domain plus the behavior rules for this server's tools. Follow it, search those domains before answering from memory and re-fetch it mid-session with the same call whenever you need it again.";

#[derive(Serialize)]
struct JsonPromptDomain<'a> {
    name: &'a str,
    bullets: &'a [String],
    preferred: bool,
    /// Present and true only on a row the caller cannot write; a writable
    /// row keeps the shape it always had. Not the top-level `read_only`,
    /// which is the instance.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    read_only: bool,
    /// Present only on a row with open reflect items.
    #[serde(skip_serializing_if = "is_zero")]
    reflect_open: u64,
}

#[derive(Serialize)]
struct JsonPrompt<'a> {
    version: u32,
    kind: &'static str,
    read_only: bool,
    workspace: String,
    domains: Vec<JsonPromptDomain<'a>>,
}

/// Render the prompt as JSON: `{version: 1, kind: "system", read_only, workspace,
/// domains: [{name, bullets, preferred, read_only?, reflect_open?}]}`. `read_only` is always present;
/// `kind` is additive and `version` stays 1.
pub fn render_json(output: &PromptOutput) -> String {
    let wrapped = JsonPrompt {
        version: 1,
        kind: "system",
        read_only: output.read_only,
        workspace: output.workspace.display().to_string(),
        domains: output
            .domains
            .iter()
            .map(|d| JsonPromptDomain {
                name: &d.name,
                bullets: &d.bullets,
                preferred: d.preferred,
                read_only: d.read_only,
                reflect_open: d.reflect_open,
            })
            .collect(),
    };
    serde_json::to_string_pretty(&wrapped).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DomainEntry, GlobalConfig};

    fn manifest_source(when_to_use: &[&str]) -> String {
        let bullets: String = when_to_use.iter().map(|b| format!("- {b}\n")).collect();
        format!(
            "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n# Test Domain\n\n## Scope\n\n- test scope\n\n## When to Use\n\n{bullets}"
        )
    }

    /// Two domains on disk: `alpha` is preferred and has a `MANIFEST.md`,
    /// `beta` has none at all, exercising the placeholder-routing-line and
    /// warning path in the same fixture used to prove determinism.
    fn fixture() -> (tempfile::TempDir, GlobalConfig) {
        let tmp = tempfile::tempdir().unwrap();
        let alpha = tmp.path().join("alpha");
        let beta = tmp.path().join("beta");
        std::fs::create_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&beta).unwrap();
        std::fs::write(
            alpha.join("MANIFEST.md"),
            manifest_source(&[
                "When asked about alpha things",
                "When comparing alpha to beta",
            ]),
        )
        .unwrap();
        std::fs::write(
            tmp.path().join(".crystalline.yaml"),
            "preferred_domains:\n- alpha\n",
        )
        .unwrap();

        let mut domains = indexmap::IndexMap::new();
        domains.insert("alpha".to_string(), DomainEntry::file(alpha));
        domains.insert("beta".to_string(), DomainEntry::file(beta));

        let global = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };
        (tmp, global)
    }

    // Determinism contract, part (a): generate + render twice from the same
    // on-disk inputs must produce byte-identical output, for both formats.

    #[test]
    fn generate_and_render_text_is_byte_identical_across_repeated_runs() {
        let (tmp, global) = fixture();
        let first = render_text(&generate_prompt(&global, tmp.path(), &BTreeMap::new()));
        let second = render_text(&generate_prompt(&global, tmp.path(), &BTreeMap::new()));
        assert_eq!(first.as_bytes(), second.as_bytes());
    }

    #[test]
    fn generate_and_render_json_is_byte_identical_across_repeated_runs() {
        let (tmp, global) = fixture();
        let first = render_json(&generate_prompt(&global, tmp.path(), &BTreeMap::new()));
        let second = render_json(&generate_prompt(&global, tmp.path(), &BTreeMap::new()));
        assert_eq!(first.as_bytes(), second.as_bytes());
    }

    #[test]
    fn render_text_names_the_mcp_server_and_exact_tool_names() {
        let (tmp, global) = fixture();
        let text = render_text(&generate_prompt(&global, tmp.path(), &BTreeMap::new()));
        assert!(text.contains("crystalline MCP server"));
        for tool in [
            "search_engrams",
            "write_engram",
            "edit_engram",
            "move_engram",
            "delete_engram",
            "build_context",
            "read_engram",
            "list_domains",
        ] {
            assert!(
                text.contains(tool),
                "expected the rendered text to mention {tool}:\n{text}"
            );
        }
    }

    #[test]
    fn render_json_reports_kind_system() {
        let (tmp, global) = fixture();
        let json = render_json(&generate_prompt(&global, tmp.path(), &BTreeMap::new()));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["kind"], "system");
    }

    /// Generate a prompt and force the read-only variant on, the way the
    /// `--read-only` flag does at the CLI boundary.
    fn read_only_output(tmp: &tempfile::TempDir, global: &GlobalConfig) -> PromptOutput {
        let mut output = generate_prompt(global, tmp.path(), &BTreeMap::new());
        output.read_only = true;
        output
    }

    #[test]
    fn read_write_default_names_the_mutating_tools() {
        let (tmp, global) = fixture();
        let output = generate_prompt(&global, tmp.path(), &BTreeMap::new());
        assert!(!output.read_only, "default mode is read-write");
        let text = render_text(&output);
        assert!(text.contains("write_engram, edit_engram, move_engram and delete_engram"));
    }

    #[test]
    fn read_only_text_drops_the_write_line_and_names_no_mutating_tools() {
        let (tmp, global) = fixture();
        let text = render_text(&read_only_output(&tmp, &global));
        // The read-only line is present.
        assert!(
            text.contains("read-only and curated externally"),
            "read-only line expected:\n{text}"
        );
        // None of the four content-mutating tool names this block writes
        // appear anywhere.
        for tool in [
            "write_engram",
            "edit_engram",
            "move_engram",
            "delete_engram",
        ] {
            assert!(
                !text.contains(tool),
                "{tool} must not appear in the read-only prompt:\n{text}"
            );
        }
        // The read tools an agent still needs are named.
        assert!(text.contains("search_engrams"));
        assert!(text.contains("build_context"));
    }

    #[test]
    fn render_json_carries_the_read_only_flag_in_both_modes() {
        let (tmp, global) = fixture();

        let rw = render_json(&generate_prompt(&global, tmp.path(), &BTreeMap::new()));
        let rw_value: serde_json::Value = serde_json::from_str(&rw).unwrap();
        assert_eq!(rw_value["read_only"], serde_json::json!(false));

        let ro = render_json(&read_only_output(&tmp, &global));
        let ro_value: serde_json::Value = serde_json::from_str(&ro).unwrap();
        assert_eq!(ro_value["read_only"], serde_json::json!(true));
    }

    #[test]
    fn determinism_holds_in_read_only_mode() {
        let (tmp, global) = fixture();
        let first_text = render_text(&read_only_output(&tmp, &global));
        let second_text = render_text(&read_only_output(&tmp, &global));
        assert_eq!(first_text.as_bytes(), second_text.as_bytes());

        let first_json = render_json(&read_only_output(&tmp, &global));
        let second_json = render_json(&read_only_output(&tmp, &global));
        assert_eq!(first_json.as_bytes(), second_json.as_bytes());
    }

    // --- unscoped prompt + instructions renderer -----------------------------

    /// A config whose `prompt.rules` would exclude `beta` for any workspace,
    /// proving the unscoped generator ignores those filters entirely.
    fn fixture_with_prompt_rules() -> (tempfile::TempDir, GlobalConfig) {
        let (tmp, mut global) = fixture();
        let mut rules = indexmap::IndexMap::new();
        rules.insert(
            "**".to_string(),
            crate::config::PromptRule {
                include: Some(vec!["alpha".to_string()]),
                exclude: None,
            },
        );
        global.prompt = Some(crate::config::PromptConfig { rules });
        (tmp, global)
    }

    /// Review M4: a rule names a lent domain by its local name like any
    /// other. An include list that names only a lent domain keeps only it,
    /// an exclude drops it, and no matching rule keeps everything.
    #[test]
    fn prompt_rules_apply_to_the_names_a_server_lends() {
        let (tmp, mut global) = fixture_with_prompt_rules();
        let lent = vec!["jordi-acme".to_string()];
        let names = |g: &GlobalConfig| -> Vec<String> {
            included_domain_names_among(g, tmp.path(), &lent)
                .into_iter()
                .collect()
        };
        assert_eq!(names(&global), vec!["alpha"], "include alpha only");
        fn rule(g: &mut GlobalConfig) -> &mut crate::config::PromptRule {
            g.prompt.as_mut().unwrap().rules.get_mut("**").unwrap()
        }
        rule(&mut global).include = Some(vec!["jordi-acme".to_string()]);
        assert_eq!(names(&global), vec!["jordi-acme"]);
        rule(&mut global).include = None;
        rule(&mut global).exclude = Some(vec!["jordi-acme".to_string()]);
        assert_eq!(names(&global), vec!["alpha", "beta"]);
        global.prompt = None;
        assert_eq!(names(&global), vec!["alpha", "beta", "jordi-acme"]);
    }

    #[test]
    fn unscoped_ignores_prompt_rules_and_marks_nothing_preferred() {
        let (_tmp, global) = fixture_with_prompt_rules();
        let output = generate_prompt_unscoped(&global, &BTreeMap::new());
        // Every registered domain is present, `beta` included despite the
        // include-only rule that would drop it in the scoped path.
        let names: Vec<&str> = output.domains.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta"]);
        // No workspace means no preferred reorder: nothing is ever preferred.
        assert!(output.domains.iter().all(|d| !d.preferred));
    }

    /// `restrict_to_domains` cannot resurrect a domain `prompt.rules` already
    /// dropped for this workspace: naming the excluded domain alongside an
    /// included one still renders only the included one. The scoped
    /// `generate_prompt` (not the unscoped generator) is what makes this
    /// true - it never hands the excluded domain to the filter in the first
    /// place, and a filter that only ever removes can't add it back.
    #[test]
    fn restrict_to_domains_cannot_undo_a_workspace_exclusion() {
        let (tmp, global) = fixture_with_prompt_rules();
        let mut output = generate_prompt(&global, tmp.path(), &BTreeMap::new());
        // The workspace scoping already dropped `beta` for this workspace,
        // same as `unscoped_ignores_prompt_rules_and_marks_nothing_preferred`
        // proves the unscoped path does not.
        assert!(
            output.domains.iter().all(|d| d.name != "beta"),
            "prompt.rules should have already excluded beta: {output:?}"
        );

        restrict_to_domains(&mut output, &["alpha".to_string(), "beta".to_string()]);
        let names: Vec<&str> = output.domains.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["alpha"],
            "naming an excluded domain must not add it back: {names:?}"
        );
    }

    /// The onboarding block is in the same order the domain listing is.
    ///
    /// Registration order is what the config map preserves and it means
    /// nothing to a reader; worse, the block served at session start and the
    /// index an agent re-fetches mid-session through `list_domains` are two
    /// views of one thing, and two orders would read as two answers.
    #[test]
    fn unscoped_sorts_the_domains_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        let mut domains = indexmap::IndexMap::new();
        // Registered in the order somebody happened to add them. `Falcon` and
        // `falconry` are the pair that pins the comparison as case-insensitive
        // rather than byte-wise.
        for name in ["zebra", "mercury", "Falcon", "falconry"] {
            let root = tmp.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("MANIFEST.md"), manifest_source(&["when routing"])).unwrap();
            domains.insert(name.to_string(), DomainEntry::file(root));
        }
        let global = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };

        let output = generate_prompt_unscoped(&global, &BTreeMap::new());
        let names: Vec<&str> = output.domains.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, vec!["Falcon", "falconry", "mercury", "zebra"]);
    }

    #[test]
    fn render_instructions_caps_bullets_at_three() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("many");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("MANIFEST.md"),
            manifest_source(&["one", "two", "three", "four", "five"]),
        )
        .unwrap();
        let mut domains = indexmap::IndexMap::new();
        domains.insert("many".to_string(), DomainEntry::file(root));
        let global = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };

        let output = generate_prompt_unscoped(&global, &BTreeMap::new());
        // The domain really has five bullets; the CLI text shows them all.
        assert_eq!(output.domains[0].bullets.len(), 5);
        let text = render_instructions(&output);
        let line = text
            .lines()
            .find(|l| l.starts_with("- many:"))
            .expect("a routing line for the many domain");
        assert!(line.contains("one; two; three"), "first three kept: {line}");
        assert!(
            !line.contains("four") && !line.contains("five"),
            "bullets past three dropped: {line}"
        );
    }

    #[test]
    fn render_instructions_read_only_names_no_mutating_tool() {
        let (_tmp, global) = fixture();
        let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
        output.read_only = true;
        let text = render_instructions(&output);
        assert!(
            text.contains("read-only and curated externally"),
            "read-only behavior line expected:\n{text}"
        );
        for tool in [
            "write_engram",
            "edit_engram",
            "move_engram",
            "delete_engram",
        ] {
            assert!(
                !text.contains(tool),
                "{tool} must not appear read-only:\n{text}"
            );
        }
        // The read tools an agent still needs are named.
        assert!(text.contains("search_engrams"));
        assert!(text.contains("build_context"));
    }

    /// A remote client may truncate the instructions it shows the model, so
    /// the head of the block has to stand on its own: the fallback that
    /// re-fetches the whole index must be inside the first 512 bytes in both
    /// modes, even with no domain registered at all.
    #[test]
    fn render_instructions_first_512_bytes_carry_the_fallback_call() {
        let global = GlobalConfig::default();
        let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
        assert!(output.domains.is_empty());
        for read_only in [false, true] {
            output.read_only = read_only;
            let text = render_instructions(&output);
            let head = std::str::from_utf8(&text.as_bytes()[..512.min(text.len())]).unwrap();
            assert!(
                head.contains("list_domains"),
                "read_only={read_only}: list_domains expected in the first 512 bytes:\n{head}"
            );
            assert!(
                head.contains("include_routing=true"),
                "read_only={read_only}: include_routing=true expected in the first 512 bytes:\n{head}"
            );
        }
    }

    /// The instructions order is header, intro, Behavior block, domain lines,
    /// so a client that truncates the tail only ever loses the re-fetchable
    /// domain list.
    #[test]
    fn render_instructions_puts_the_behavior_block_above_the_domain_lines() {
        let (_tmp, global) = fixture();
        let text = render_instructions(&generate_prompt_unscoped(&global, &BTreeMap::new()));
        let behavior = text.find("Behavior:").expect("a behavior block");
        let domains = text.find("Domains:").expect("a domains section");
        let alpha = text.find("- alpha:").expect("a routing line for alpha");
        assert!(
            behavior < domains && domains < alpha,
            "expected Behavior before the domain lines:\n{text}"
        );
        // The CLI renderer keeps its own domains-first order.
        let cli = render_text(&generate_prompt(&global, _tmp.path(), &BTreeMap::new()));
        assert!(
            cli.find("- alpha").unwrap() < cli.find("Behavior:").unwrap(),
            "render_text keeps domains first:\n{cli}"
        );
    }

    /// The two search-first rules open the Behavior block, in both variants,
    /// in every rendering of it: the session-hook block [`render_text`]
    /// writes, the MCP `instructions` [`render_instructions`] writes and the
    /// [`behavior_bullets`] list the `list_domains` tool returns verbatim.
    /// They say *when* to search, which the rest of the block never did, so
    /// they come before the routing rules that say how.
    #[test]
    fn the_search_first_rules_open_the_behavior_block_in_every_rendering() {
        const ANSWER: &str = "Search before you answer: run search_engrams before any answer from memory or a web search, also for research, compare, evaluate and recommend questions; Crystalline may already hold an earlier answer, a decision or your person's own preference.";
        const START: &str = "Search before you start: a task begins with search_engrams on its subject, so what an earlier session learned shapes the work instead of being rediscovered after the fact.";

        let (_tmp, global) = fixture();
        for read_only in [false, true] {
            // The list `list_domains` hands a remote client.
            let bullets = behavior_bullets(read_only);
            assert_eq!(bullets[0], ANSWER, "read_only={read_only}: first rule");
            assert_eq!(bullets[1], START, "read_only={read_only}: second rule");

            // Both onboarding renderers open their Behavior block with the
            // same two lines, in the same order.
            let opening = format!("Behavior:\n- {ANSWER}\n- {START}\n");
            let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
            output.read_only = read_only;
            for (channel, text) in [
                ("render_text", render_text(&output)),
                ("render_instructions", render_instructions(&output)),
            ] {
                let block = text.find("Behavior:\n").expect("a behavior block");
                assert!(
                    text[block..].starts_with(&opening),
                    "read_only={read_only} {channel}: the two search-first rules open the block:\n{text}"
                );
            }
        }

        // Read-only keeps its curated-externally sentence, after the two.
        let read_only = behavior_bullets(true);
        assert!(
            read_only
                .iter()
                .skip(2)
                .any(|b| b.contains("read-only and curated externally")),
            "the curated sentence follows the two rules: {read_only:?}"
        );
    }

    /// The tentative rule is in the hook block and the `list_domains` list in
    /// both modes, and never in the budgeted MCP instructions: a change that
    /// moves it there (or drops it from the other two) has to look here.
    #[test]
    fn the_tentative_rule_is_in_the_hook_block_and_list_domains_but_not_the_instructions() {
        assert_eq!(
            TENTATIVE_BULLET,
            "Status draft, proposed, idea, poc or open is tentative: name it so and let your person choose."
        );
        for status in crate::TENTATIVE_STATUSES {
            assert!(TENTATIVE_BULLET.contains(status), "{status}");
        }
        let line = format!("- {TENTATIVE_BULLET}\n");
        let (_tmp, global) = fixture();
        for read_only in [false, true] {
            assert!(
                behavior_bullets(read_only)
                    .iter()
                    .any(|b| b == TENTATIVE_BULLET),
                "read_only={read_only}: list_domains behavior"
            );
            let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
            output.read_only = read_only;
            let hook = render_text(&output);
            assert!(hook.contains(&line), "read_only={read_only} hook:\n{hook}");
            let text = render_instructions(&output);
            assert!(
                !text.contains(TENTATIVE_BULLET),
                "read_only={read_only}:\n{text}"
            );
            // Every other rule is there, in the same order, the last one
            // without its re-fetch clause.
            let expected: String = behavior_bullets(read_only)
                .iter()
                .filter(|b| *b != TENTATIVE_BULLET)
                .map(|b| match b.strip_suffix(REFETCH_CLAUSE) {
                    Some(head) => format!("- {head}.\n"),
                    None => format!("- {b}\n"),
                })
                .collect();
            assert!(
                text.contains(&format!("Behavior:\n{expected}")),
                "read_only={read_only}:\n{text}"
            );
        }
    }

    /// The budgeted instructions end the last rule before its re-fetch
    /// clause, because their intro already says the same in both modes; the
    /// hook block and the `list_domains` list keep the clause.
    #[test]
    fn the_refetch_clause_is_left_to_the_intro_in_the_instructions() {
        const LAST: &str =
            "- Read a MANIFEST with read_engram only when the routing line is not enough.\n";
        let (_tmp, global) = fixture();
        for read_only in [false, true] {
            assert!(
                behavior_bullets(read_only)
                    .last()
                    .unwrap()
                    .ends_with(REFETCH_CLAUSE),
                "read_only={read_only}: list_domains keeps it"
            );
            let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
            output.read_only = read_only;
            let hook = render_text(&output);
            assert!(
                hook.contains(REFETCH_CLAUSE),
                "read_only={read_only}:\n{hook}"
            );
            let text = render_instructions(&output);
            assert!(text.contains(LAST), "read_only={read_only}:\n{text}");
            assert!(
                !text.contains("re-fetches"),
                "read_only={read_only}:\n{text}"
            );
            // The intro still tells a pure MCP client where the index is.
            assert!(
                text.contains(
                    "list_domains with include_routing=true returns this index and its behavior rules at any time."
                ),
                "read_only={read_only}:\n{text}"
            );
        }
    }

    /// Scaffold `count` file domains, each with `bullets_per_domain` routing
    /// bullets, the way the CLI latency test scaffolds a large registry.
    fn many_domains(count: usize, bullets_per_domain: usize) -> (tempfile::TempDir, GlobalConfig) {
        let tmp = tempfile::tempdir().unwrap();
        let mut domains = indexmap::IndexMap::new();
        for i in 0..count {
            let name = format!("domain{i:02}");
            let dir = tmp.path().join(&name);
            std::fs::create_dir_all(&dir).unwrap();
            let bullets: Vec<String> = (0..bullets_per_domain)
                .map(|b| format!("When a task touches {name} aspect {b}"))
                .collect();
            let refs: Vec<&str> = bullets.iter().map(|s| s.as_str()).collect();
            std::fs::write(dir.join("MANIFEST.md"), manifest_source(&refs)).unwrap();
            domains.insert(name, DomainEntry::file(dir));
        }
        let global = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };
        (tmp, global)
    }

    /// The budget contract: Claude Code's tool-search mode truncates a server's
    /// initialize instructions at roughly 2KB, so the whole rendered block has
    /// to fit under 2048 bytes however many domains are registered, in both
    /// modes.
    #[test]
    fn render_instructions_stays_under_2kb_for_a_large_registry() {
        for count in [0usize, 1, 2, 5, 30, 200] {
            let (_tmp, global) = many_domains(count, 5);
            let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
            for read_only in [false, true] {
                output.read_only = read_only;
                let text = render_instructions(&output);
                assert!(
                    text.len() <= 2048,
                    "count={count} read_only={read_only}: {} bytes rendered:\n{text}",
                    text.len()
                );
                assert!(
                    text.len() <= INSTRUCTIONS_BUDGET,
                    "count={count} read_only={read_only}: {} bytes exceeds the budget",
                    text.len()
                );
                // The fixed head survives at every size.
                assert!(text.starts_with("CRYSTALLINE KNOWLEDGE ROUTING"));
                assert!(text.contains("Behavior:"));
                assert!(text.contains("include_routing=true"));
            }
        }
    }

    /// Degradation happens in three deterministic steps: full routing lines,
    /// then one bullet per line, then one compact line of names with their
    /// first routing words, then a single count line. Each tier is reached by
    /// growing the registry and every tier renders identically twice.
    #[test]
    fn render_instructions_degrades_deterministically_in_four_tiers() {
        // Tier 1: a small registry keeps three bullets per routing line.
        let (_t1, small) = many_domains(1, 5);
        let tier1 = render_instructions(&generate_prompt_unscoped(&small, &BTreeMap::new()));
        assert!(
            tier1.contains("aspect 0; When a task touches domain00 aspect 1; When a task touches domain00 aspect 2"),
            "three bullets kept:\n{tier1}"
        );

        // Tier 2: enough domains to blow the budget at three bullets each, but
        // not at one - one routing line per domain survives, trimmed. The
        // count tracks the size of the fixed head: every byte the Behavior
        // block gains is a byte the domain lines lose, so a head that grows
        // pulls this number down and a head that shrinks lets it rise.
        // The skills sentence (`SKILLS_HINT`) took it from five to three,
        // and the wider search-first rule in 0.38.0 left it at three.
        let (_t2, mid) = many_domains(3, 5);
        let tier2 = render_instructions(&generate_prompt_unscoped(&mid, &BTreeMap::new()));
        assert!(
            tier2.contains("- domain02: When a task touches domain02 aspect 0\n"),
            "one bullet per domain:\n{tier2}"
        );
        assert!(
            !tier2.contains("aspect 1"),
            "second bullet dropped:\n{tier2}"
        );
        assert!(
            !tier2.contains("domains registered;"),
            "not yet the count line:\n{tier2}"
        );

        // Tier 3: too many domains for one bullet per line, few enough for
        // their names: one compact line names every domain with its first
        // Scope words (`test scope` in this fixture).
        let (_t3, many) = many_domains(8, 5);
        let tier3 = render_instructions(&generate_prompt_unscoped(&many, &BTreeMap::new()));
        let section = &tier3[tier3.find("Domains:\n").unwrap()..];
        assert!(
            section.starts_with("Domains:\ndomain00: test scope;"),
            "compact line:\n{tier3}"
        );
        assert!(
            section.contains("; domain07: test scope\n"),
            "every name:\n{tier3}"
        );
        assert!(
            !section.contains("- domain00:"),
            "no routing lines:\n{tier3}"
        );
        assert!(
            !section.contains("domains registered;"),
            "not yet the count line:\n{tier3}"
        );

        // Tier 4: a registry too large for even the bare names collapses to
        // the count line, which points back at the same re-fetch call.
        let (_t4, big) = many_domains(200, 5);
        let tier4 = render_instructions(&generate_prompt_unscoped(&big, &BTreeMap::new()));
        assert!(
            tier4.contains(
                "200 domains registered; list_domains with include_routing=true returns the full index and its behavior rules."
            ),
            "count line:\n{tier4}"
        );
        assert!(!tier4.contains("domain00"), "no domain named:\n{tier4}");

        // Every tier is a pure function of its input.
        for (global, rendered) in [
            (&small, &tier1),
            (&mid, &tier2),
            (&many, &tier3),
            (&big, &tier4),
        ] {
            let again = render_instructions(&generate_prompt_unscoped(global, &BTreeMap::new()));
            assert_eq!(again.as_bytes(), rendered.as_bytes());
        }
    }

    /// The count line reads as a sentence for a single domain too.
    #[test]
    fn the_count_line_is_singular_for_one_domain() {
        let (_tmp, global) = many_domains(1, 5);
        let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
        // Force the count line by giving the one domain a name no budget
        // could hold: a long routing line alone only shortens its hint.
        output.domains[0].name = "x".repeat(INSTRUCTIONS_BUDGET);
        let text = render_instructions(&output);
        assert!(
            text.contains("1 domain registered; list_domains with include_routing=true"),
            "singular count line:\n{text}"
        );
    }

    /// A [`PromptOutput`] over `domains` (name, routing bullets) in the given
    /// order, built by hand so a test can shape the routing lines freely.
    fn output_of(domains: &[(&str, &[&str])]) -> PromptOutput {
        PromptOutput {
            workspace: PathBuf::new(),
            domains: domains
                .iter()
                .map(|(name, bullets)| PromptDomain {
                    name: name.to_string(),
                    bullets: bullets.iter().map(|b| b.to_string()).collect(),
                    preferred: false,
                    read_only: false,
                    reflect_open: 0,
                    hint: None,
                })
                .collect(),
            warnings: Vec::new(),
            read_only: false,
            skills_tool: true,
            reserved_bytes: 0,
            places: Vec::new(),
        }
    }

    /// Task 15: on a machine with connected servers the onboarding text
    /// names the places, this machine and each server by its name, and says
    /// which tools take `server`; without one it is the same bytes as
    /// before.
    #[test]
    fn the_onboarding_names_the_places() {
        let alone = output_of(&[("notes", &["Route here for notes"])]);
        let before = render_instructions(&alone);
        assert!(!before.contains("Places:"), "{before}");
        let mut connected = alone.clone();
        connected.places = vec!["pi".to_string(), "corp".to_string()];
        let text = render_instructions(&connected);
        let line = text
            .lines()
            .find(|l| l.starts_with("Places:"))
            .expect("a places line");
        assert_eq!(
            line,
            "Places: this machine and the connected servers pi and corp. A domain from a server says where it lives (list_domains names its source); add_domain and configure take server to act on one."
        );
        assert!(
            text.find("Places:").unwrap() < text.find("Domains:").unwrap(),
            "{text}"
        );
        connected.places = vec!["pi".to_string()];
        assert!(
            render_instructions(&connected)
                .contains("Places: this machine and the connected server pi. "),
        );
    }

    /// The text under `Domains:` in a rendered `instructions` block.
    fn domains_section(text: &str) -> &str {
        let at = text.find("Domains:\n").expect("a domains section");
        &text[at + "Domains:\n".len()..]
    }

    /// Five domains whose routing lines are far too long for one line each
    /// still name every domain, in the order the full list uses, on one
    /// compact line with the first words of each routing line. This is the
    /// registry a person with a handful of real domains has; it used to
    /// collapse to the count line and leave the model unable to tell what
    /// any domain holds.
    #[test]
    fn five_domains_with_long_routing_lines_still_name_every_domain() {
        const LONG: &str = "with every vendor, tool and service we use or tried, the architecture decisions behind them, who owns which system and what we learned when a rollout went wrong";
        let bullets: Vec<String> = [
            "Engineering",
            "Hiring",
            "Production",
            "Preferences",
            "Books",
        ]
        .iter()
        .map(|topic| format!("{topic} questions, {LONG}"))
        .collect();
        let names = ["kestrel", "hiring", "infra", "personal", "reading"];
        let mut output = output_of(&[]);
        // Three long bullets each, as a real MANIFEST tends to have.
        output.domains = names
            .iter()
            .zip(&bullets)
            .map(|(name, bullet)| PromptDomain {
                name: name.to_string(),
                bullets: vec![bullet.clone(), bullet.clone(), bullet.clone()],
                preferred: false,
                read_only: *name == "infra",
                reflect_open: 0,
                hint: None,
            })
            .collect();

        for read_only in [false, true] {
            for skills_tool in [true, false] {
                output.read_only = read_only;
                output.skills_tool = skills_tool;
                let text = render_instructions(&output);
                let at = format!("read_only={read_only} skills_tool={skills_tool}");
                assert!(
                    text.len() <= INSTRUCTIONS_BUDGET,
                    "{at}: {} bytes exceeds the budget:\n{text}",
                    text.len()
                );
                let section = domains_section(&text);
                assert!(
                    !section.contains("registered; list_domains"),
                    "{at}: the names fit, so no count line:\n{text}"
                );
                assert_eq!(
                    section.lines().count(),
                    1,
                    "{at}: one compact line:\n{text}"
                );
                // Every name, in the order the full list uses: the label of
                // each `; `-separated entry, without its marker.
                let labels: Vec<&str> = section
                    .trim_end()
                    .split("; ")
                    .map(|entry| entry.split(':').next().unwrap())
                    .map(|label| label.trim_end_matches(" (read-only)"))
                    .collect();
                assert_eq!(labels, names, "{at}: every name, in order:\n{text}");
                // Words come from the routing line, after the name, and the
                // read-only marker stays with its domain.
                assert!(
                    section.starts_with("kestrel: Engineering questions"),
                    "{at}: the first routing words follow the name:\n{text}"
                );
                assert!(
                    section.contains("infra (read-only): Production"),
                    "{at}: the read-only marker stays:\n{text}"
                );
                // Words are cut whole, and never past the routing line.
                assert!(
                    !section.contains("went wrong"),
                    "{at}: the hints are cut to fit:\n{text}"
                );
            }
        }
    }

    /// The compact line drops words before it drops a name: with room for the
    /// names and only a little more, each domain keeps the same number of
    /// leading words, a cut word loses its trailing punctuation, and a domain
    /// is never left out.
    #[test]
    fn the_compact_line_drops_words_before_names() {
        const BULLET: &str = "Alpha, beta: gamma delta epsilon zeta eta theta";
        let names: Vec<String> = (0..5).map(|i| format!("area{i}")).collect();
        let bullets = [BULLET];
        let domains: Vec<(&str, &[&str])> =
            names.iter().map(|n| (n.as_str(), &bullets[..])).collect();
        let output = output_of(&domains);
        // `room` counts the line and its newline, as the block spends them.
        let two_words = "area0: Alpha, beta; area1: Alpha, beta; area2: Alpha, beta; area3: Alpha, beta; area4: Alpha, beta\n";
        let one_word = "area0: Alpha; area1: Alpha; area2: Alpha; area3: Alpha; area4: Alpha\n";
        let bare = "area0; area1; area2; area3; area4\n";
        let line = compact_domain_line(&output, two_words.len());
        assert_eq!(line.as_deref(), Some(two_words.trim_end_matches('\n')));
        let line = compact_domain_line(&output, two_words.len() - 1);
        assert_eq!(line.as_deref(), Some(one_word.trim_end_matches('\n')));
        let line = compact_domain_line(&output, bare.len());
        assert_eq!(line.as_deref(), Some(bare.trim_end_matches('\n')));
        assert_eq!(compact_domain_line(&output, bare.len() - 1), None);
    }

    /// The five domains of the search-first benchmark's kestrel workspace,
    /// with their real Scope and When to Use bullets, as MANIFESTs on disk.
    fn kestrel_domains() -> (tempfile::TempDir, GlobalConfig) {
        const DOMAINS: [(&str, &str, &str); 5] = [
            (
                "kestrel",
                "Kestrel Labs engineering: the vendors, tools and services we use or tried",
                "Questions about Kestrel Labs tools, vendors, decisions or owners",
            ),
            (
                "hiring",
                "How Kestrel Labs hires: interview loop and offers",
                "Questions about hiring",
            ),
            (
                "infra",
                "Production operations: deploys, rollbacks and on-call",
                "Questions about running production",
            ),
            (
                "personal",
                "My own preferences, gear and purchases",
                "Questions about what I use, like or bought",
            ),
            ("reading", "Notes on books I read", "Questions about books"),
        ];
        let tmp = tempfile::tempdir().unwrap();
        let mut domains = indexmap::IndexMap::new();
        for (name, scope, when) in DOMAINS {
            let dir = tmp.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("MANIFEST.md"),
                format!(
                    "---\ntype: manifest\ntitle: {name}\npermalink: manifest\ntags:\n- manifest\nstatus: stable\nrecorded_at: 2026-11-30\n---\n\n# {name}\n\n## Scope\n\n- {scope}\n\n## When to Use\n\n- {when}\n"
                ),
            )
            .unwrap();
            domains.insert(name.to_string(), DomainEntry::file(dir));
        }
        let global = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };
        (tmp, global)
    }

    /// The compact line takes its words from the first Scope sentence, so a
    /// domain reads as what it holds rather than "Questions about"; the When
    /// to Use bullets stay the routing lines of the full tiers.
    #[test]
    fn the_compact_hint_is_the_first_scope_sentence() {
        let (_tmp, global) = kestrel_domains();
        let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
        output.reserved_bytes = TOON_INSTRUCTIONS_NOTE.len();
        assert_eq!(
            output.domains[2].hint.as_deref(),
            Some("Kestrel Labs engineering: the vendors, tools and services we use or tried")
        );
        assert_eq!(
            output.domains[2].bullets,
            vec!["Questions about Kestrel Labs tools, vendors, decisions or owners"]
        );
        let text = render_instructions(&output);
        let section = domains_section(&text);
        assert!(
            section.starts_with("hiring: How") && section.contains("; kestrel: Kestrel"),
            "the hints come from Scope:\n{text}"
        );
        assert!(
            !section.contains("Questions about"),
            "no hint from When to Use:\n{text}"
        );
        // A cut hint never ends on a filler word or a colon.
        assert!(
            section.contains("kestrel: Kestrel Labs engineering;")
                && section.contains("reading: Notes on books\n"),
            "fillers trimmed:\n{text}"
        );

        assert_eq!(
            first_sentence("Notes on books. More later."),
            Some("Notes on books".into())
        );
        assert_eq!(
            first_sentence("Version 1.2 notes"),
            Some("Version 1.2 notes".into())
        );
        assert_eq!(first_sentence("  .  "), None);
        // A common abbreviation does not end the sentence.
        assert_eq!(
            first_sentence("Tools, e.g. deploys, i.e. rollbacks, etc. and more vs. less. Next"),
            Some("Tools, e.g. deploys, i.e. rollbacks, etc. and more vs. less".into())
        );
        // Nor does one behind an opening bracket or quote, in any case.
        assert_eq!(
            first_sentence("Tools (e.g. deploys) and \"E.G. rollbacks\". Next"),
            Some("Tools (e.g. deploys) and \"E.G. rollbacks\"".into())
        );
        assert_eq!(
            first_sentence("Tools [i.e. deploys] only. Next"),
            Some("Tools [i.e. deploys] only".into())
        );
    }

    /// What the server sends for the kestrel workspace (the block plus the
    /// TOON note) fits [`INSTRUCTIONS_BUDGET`], and so a client's 2048-byte
    /// cut, in every variant, and still names every domain.
    #[test]
    fn the_served_block_for_five_kestrel_domains_fits_the_budget() {
        let (_tmp, global) = kestrel_domains();
        for read_only in [false, true] {
            for skills_tool in [true, false] {
                let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
                output.read_only = read_only;
                output.skills_tool = skills_tool;
                output.reserved_bytes = TOON_INSTRUCTIONS_NOTE.len();
                let served = format!("{}{TOON_INSTRUCTIONS_NOTE}", render_instructions(&output));
                let at = format!("read_only={read_only} skills_tool={skills_tool}");
                assert!(
                    served.len() <= INSTRUCTIONS_BUDGET,
                    "{at}: {} bytes served:\n{served}",
                    served.len()
                );
                for name in ["hiring", "infra", "kestrel", "personal", "reading"] {
                    assert!(
                        domains_section(&served).contains(name),
                        "{at}: {name} named:\n{served}"
                    );
                }
            }
        }
    }

    /// The count tier has nothing smaller to fall back to: the full head, a
    /// count line and the TOON note must fit on their own. Pinned for the
    /// largest head (read-write, skills hint) and a three-digit count, so a
    /// rule that grows the head fails here first.
    ///
    /// The margin is small: 84 bytes in 0.38.0 (head 1658, count line 110,
    /// note 138, 1906 of 1990). It was 11 bytes before the re-fetch clause
    /// left the budgeted rules.
    #[test]
    fn the_count_tier_and_the_note_fit_the_budget() {
        for read_only in [false, true] {
            let names: Vec<String> = (0..999).map(|i| format!("d{i}")).collect();
            let bullets = ["x"];
            let domains: Vec<(&str, &[&str])> =
                names.iter().map(|n| (n.as_str(), &bullets[..])).collect();
            let mut output = output_of(&domains);
            output.read_only = read_only;
            output.reserved_bytes = TOON_INSTRUCTIONS_NOTE.len();
            let served = format!("{}{TOON_INSTRUCTIONS_NOTE}", render_instructions(&output));
            assert!(
                served.contains("999 domains registered;"),
                "read_only={read_only}: the names do not fit, so the count tier:\n{served}"
            );
            assert!(
                served.len() <= INSTRUCTIONS_BUDGET,
                "read_only={read_only}: {} bytes served:\n{served}",
                served.len()
            );
        }
    }

    /// A domain whose only bullet is the unavailable placeholder shows its
    /// bare name on the compact line, not a cut piece of the placeholder.
    #[test]
    fn a_placeholder_bullet_leaves_the_bare_name_on_the_compact_line() {
        let output = output_of(&[
            ("a", &["Notes on books"]),
            ("b", &["(routing information unavailable: no manifest)"]),
        ]);
        let line = compact_domain_line(&output, 200).unwrap();
        assert_eq!(line, "a: Notes on books; b");
    }

    /// A cut hint never ends on a filler word or on a colon or comma, and a
    /// `; ` inside a hint becomes `, ` so it cannot read as the separator
    /// between two domains.
    #[test]
    fn the_compact_line_trims_fillers_and_keeps_its_separator() {
        let output = output_of(&[
            ("a", &["Notes on books I read and the rest"]),
            ("b", &["Kestrel Labs engineering: the vendors"]),
            ("c", &["Deploys; rollbacks"]),
        ]);
        // Room for four words each: "Notes on books I" and "Kestrel Labs
        // engineering: the" are cut on a filler.
        let line = compact_domain_line(&output, 200).unwrap();
        assert_eq!(
            line,
            "a: Notes on books I read and the rest; b: Kestrel Labs engineering: the vendors; c: Deploys, rollbacks"
        );
        let four = "a: Notes on books; b: Kestrel Labs engineering; c: Deploys, rollbacks";
        let line = compact_domain_line(&output, four.len() + 1).unwrap();
        assert_eq!(line, four);
        assert_eq!(
            line.matches("; ").count(),
            2,
            "two separators, three domains"
        );
    }

    /// A hint that is not cut keeps its words, but a closing `;`, `,` or `:`
    /// goes, so it cannot double the separator before the next domain.
    #[test]
    fn an_uncut_hint_drops_its_closing_separator() {
        let output = output_of(&[
            ("a", &["Deploys and rollbacks;"]),
            ("b", &["Vendors,"]),
            ("c", &["Hiring:"]),
        ]);
        let line = compact_domain_line(&output, 200).unwrap();
        assert_eq!(line, "a: Deploys and rollbacks; b: Vendors; c: Hiring");
        assert!(!line.contains(";;"), "{line}");
    }

    /// A hint that ends on a known abbreviation keeps that full stop, cut or
    /// not, and a closing separator behind it still goes.
    #[test]
    fn a_hint_ending_on_an_abbreviation_keeps_its_full_stop() {
        let output = output_of(&[
            ("a", &["Tools, deploys, etc."]),
            ("b", &["Vendors vs.,"]),
            ("c", &["Hiring."]),
        ]);
        let line = compact_domain_line(&output, 200).unwrap();
        assert_eq!(line, "a: Tools, deploys, etc.; b: Vendors vs.; c: Hiring");
        // Cut after the abbreviation, it keeps the stop as well.
        assert_eq!(
            cut_hint(&["Tools,", "etc.", "and", "more"][..2]),
            "Tools, etc."
        );
        assert_eq!(
            first_sentence("Tools, deploys, etc."),
            Some("Tools, deploys, etc.".into())
        );
        assert_eq!(first_sentence("Notes."), Some("Notes".into()));
    }

    /// Only when even the bare names do not fit does the count line stay,
    /// and then it names no domain at all.
    #[test]
    fn only_the_count_line_stays_when_even_the_bare_names_do_not_fit() {
        let (_tmp, global) = many_domains(200, 1);
        for read_only in [false, true] {
            let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
            output.read_only = read_only;
            let text = render_instructions(&output);
            assert!(text.len() <= INSTRUCTIONS_BUDGET, "{} bytes", text.len());
            assert_eq!(
                domains_section(&text),
                "200 domains registered; list_domains with include_routing=true returns the full index and its behavior rules.\n",
                "read_only={read_only}:\n{text}"
            );
        }
    }

    #[test]
    fn render_instructions_is_byte_identical_across_repeated_runs() {
        let (_tmp, global) = fixture();
        let first = render_instructions(&generate_prompt_unscoped(&global, &BTreeMap::new()));
        let second = render_instructions(&generate_prompt_unscoped(&global, &BTreeMap::new()));
        assert_eq!(first.as_bytes(), second.as_bytes());
    }

    /// The minimal variant is the header plus exactly one sentence, shares the
    /// header with the full renderer and points at the same re-fetch call, so a
    /// client that gets it can still reach everything the full block carries.
    #[test]
    fn minimal_instructions_are_the_header_and_one_pointer_sentence() {
        let text = render_minimal_instructions();
        assert_eq!(
            text,
            "CRYSTALLINE KNOWLEDGE ROUTING\n\nCrystalline is your crystallized intelligence across sessions and your session hook has already delivered its full routing block; call list_domains with include_routing=true to fetch the domain index and its behavior rules again at any time.\n"
        );

        let (_tmp, global) = fixture();
        let full = render_instructions(&generate_prompt_unscoped(&global, &BTreeMap::new()));
        assert!(
            full.starts_with("CRYSTALLINE KNOWLEDGE ROUTING\n\n")
                && text.starts_with("CRYSTALLINE KNOWLEDGE ROUTING\n\n"),
            "both variants open with the same header"
        );
        assert!(
            text.contains("list_domains with include_routing=true"),
            "the pointer names the re-fetch call:\n{text}"
        );
        assert!(
            !text.contains("Behavior:") && !text.contains("Domains:"),
            "the minimal variant carries neither block:\n{text}"
        );
        assert!(
            text.len() * 4 < full.len(),
            "the point is that it is far smaller: {} vs {}",
            text.len(),
            full.len()
        );
        assert_eq!(
            render_minimal_instructions(),
            text,
            "deterministic, like every other renderer here"
        );
    }

    /// The conditional variant is the same header plus a pointer that does not
    /// claim the hook delivered anything: it is what a harness gets whose hook
    /// is installed but whose onboarding nobody has verified yet.
    #[test]
    fn conditional_instructions_are_the_header_and_the_conditional_pointer() {
        let text = render_conditional_minimal_instructions();
        assert_eq!(
            text,
            "CRYSTALLINE KNOWLEDGE ROUTING\n\nCrystalline is your crystallized intelligence across sessions. If the Crystalline knowledge routing block is not already in your context, call list_domains with include_routing=true to fetch the domain index and its behavior rules.\n"
        );
        assert_ne!(
            text,
            render_minimal_instructions(),
            "the verified variant keeps its own sentence"
        );
        assert!(
            !text.contains("has already delivered"),
            "nothing is claimed that is not known:\n{text}"
        );
    }

    /// The MCP instructions tell the agent to read the `skills` tool before
    /// its first task: a harness with no skill folder (Claude Desktop) gets
    /// the current playbooks from this server with every upgrade. Both full
    /// renderings carry the sentence, in both modes, before the Behavior
    /// block. The session-hook block, the behavior rules and the two short
    /// pointers do not: a harness with a session hook has the skills as files.
    #[test]
    fn the_instructions_point_at_the_skills_tool() {
        const HINT: &str = "Before your first Crystalline task, call the skills tool: no arguments lists them, name reads one.";
        assert_eq!(SKILLS_HINT, HINT);

        let (tmp, global) = fixture();
        for read_only in [false, true] {
            let mut output = generate_prompt_unscoped(&global, &BTreeMap::new());
            output.read_only = read_only;
            assert!(output.skills_tool, "a fresh prompt names the skills tool");
            let text = render_instructions(&output);
            let at = text
                .find(HINT)
                .unwrap_or_else(|| panic!("read_only={read_only}:\n{text}"));
            assert!(
                at < text.find("Behavior:\n").unwrap(),
                "read_only={read_only}: the hint comes before the rules:\n{text}"
            );

            let mut workspace = generate_prompt(&global, tmp.path(), &BTreeMap::new());
            workspace.read_only = read_only;
            let hook = render_text(&workspace);
            assert!(!hook.contains("skills"), "the session-hook block:\n{hook}");
            assert!(
                !behavior_bullets(read_only)
                    .iter()
                    .any(|b| b.contains("skills")),
                "read_only={read_only}: the behavior rules"
            );

            output.skills_tool = false;
            let text = render_instructions(&output);
            assert!(
                !text.contains("skills"),
                "no skills tool is listed:\n{text}"
            );
        }
        for text in [
            render_minimal_instructions(),
            render_conditional_minimal_instructions(),
        ] {
            assert!(!text.contains("skills"), "a short pointer:\n{text}");
        }
    }

    // --- prompt.rules matching (issue 95) -----------------------------------

    /// A pattern string for `dir` with forward slashes, so the glob reads the
    /// same on Windows (globset treats `\` as an escape on unix and a literal
    /// elsewhere, and matches candidate paths with `/` separators).
    fn pattern_for(dir: &std::path::Path, suffix: &str) -> String {
        format!("{}{suffix}", dir.display()).replace('\\', "/")
    }

    /// The fixture's alpha and beta, with one rule keyed by `pattern` that
    /// excludes beta.
    fn with_exclude_rule(pattern: String) -> (tempfile::TempDir, GlobalConfig) {
        let (tmp, mut global) = fixture();
        let mut rules = indexmap::IndexMap::new();
        rules.insert(
            pattern,
            crate::config::PromptRule {
                include: None,
                exclude: Some(vec!["beta".to_string()]),
            },
        );
        global.prompt = Some(crate::config::PromptConfig { rules });
        (tmp, global)
    }

    fn rendered_names(global: &GlobalConfig, workspace: &std::path::Path) -> Vec<String> {
        generate_prompt(global, workspace, &BTreeMap::new())
            .domains
            .into_iter()
            .map(|d| d.name)
            .collect()
    }

    #[test]
    fn a_trailing_double_star_rule_matches_the_folder_itself() {
        let site = tempfile::tempdir().unwrap();
        let website = site.path().join("website");
        std::fs::create_dir_all(&website).unwrap();
        let (_tmp, global) = with_exclude_rule(pattern_for(&website, "/**"));
        assert_eq!(rendered_names(&global, &website), vec!["alpha"]);
    }

    #[test]
    fn a_trailing_double_star_rule_still_matches_a_subfolder() {
        let site = tempfile::tempdir().unwrap();
        let website = site.path().join("website");
        let src = website.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let (_tmp, global) = with_exclude_rule(pattern_for(&website, "/**"));
        assert_eq!(rendered_names(&global, &src), vec!["alpha"]);
    }

    #[test]
    fn a_trailing_double_star_rule_skips_a_sibling_with_a_shared_prefix() {
        let site = tempfile::tempdir().unwrap();
        let website = site.path().join("website");
        let website2 = site.path().join("website2");
        std::fs::create_dir_all(&website2).unwrap();
        let (_tmp, global) = with_exclude_rule(pattern_for(&website, "/**"));
        assert_eq!(rendered_names(&global, &website2), vec!["alpha", "beta"]);
    }

    #[test]
    fn a_bare_double_star_rule_matches_every_workspace() {
        let site = tempfile::tempdir().unwrap();
        let (_tmp, global) = with_exclude_rule("**".to_string());
        assert_eq!(rendered_names(&global, site.path()), vec!["alpha"]);
    }

    #[test]
    fn a_relative_workspace_is_matched_as_an_absolute_path() {
        let cwd = std::env::current_dir().unwrap();
        let (_tmp, global) = with_exclude_rule(pattern_for(&cwd, "/**"));
        assert_eq!(
            rendered_names(&global, std::path::Path::new(".")),
            vec!["alpha"]
        );
    }

    /// A read-only domain's routing line says so, on both renderers, after
    /// `(preferred)` when it is both; a writable one is unchanged byte for
    /// byte. The JSON prompt names it on the locked row only.
    #[test]
    fn a_read_only_domain_line_is_marked() {
        let output = PromptOutput {
            workspace: PathBuf::new(),
            domains: vec![
                PromptDomain {
                    name: "archive".into(),
                    bullets: vec!["Old incidents".into()],
                    preferred: true,
                    read_only: true,
                    reflect_open: 0,
                    hint: None,
                },
                PromptDomain {
                    name: "eng".into(),
                    bullets: vec!["Route here".into()],
                    preferred: false,
                    read_only: false,
                    reflect_open: 0,
                    hint: None,
                },
            ],
            warnings: Vec::new(),
            read_only: false,
            skills_tool: true,
            reserved_bytes: 0,
            places: Vec::new(),
        };
        let text = render_text(&output);
        assert!(
            text.contains("- archive (preferred) (read-only): Old incidents\n"),
            "{text}"
        );
        assert!(text.contains("- eng: Route here\n"), "{text}");
        let instructions = render_instructions(&output);
        assert!(
            instructions.contains("- archive (preferred) (read-only): Old incidents\n"),
            "{instructions}"
        );
        let json: serde_json::Value = serde_json::from_str(&render_json(&output)).unwrap();
        assert_eq!(json["domains"][0]["read_only"], true, "{json}");
        assert!(
            json["domains"][1].get("read_only").is_none(),
            "a writable row keeps its shape: {json}"
        );
        assert_eq!(
            json["read_only"], false,
            "the top-level key is still the instance"
        );
    }

    /// A file domain's flag is read from its MANIFEST on disk, like its
    /// bullets; a virtual one is the caller's to set.
    #[test]
    fn a_file_domain_reads_its_flag_from_the_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("archive");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("MANIFEST.md"),
            "---\ntype: manifest\ntitle: archive\npermalink: manifest\nread_only: on\n---\n\n## When to Use\n\n- Old incidents\n",
        )
        .unwrap();
        let mut global = GlobalConfig::default();
        global
            .domains
            .insert("archive".into(), DomainEntry::file(dir));
        global
            .domains
            .insert("notes".into(), DomainEntry::virtual_domain());
        let output = generate_prompt_unscoped(&global, &BTreeMap::new());
        let row = |name: &str| output.domains.iter().find(|d| d.name == name).unwrap();
        assert!(row("archive").read_only);
        assert!(!row("notes").read_only);
    }
    #[test]
    fn a_domain_with_open_reflect_items_says_so_in_its_routing_line() {
        let mut output = PromptOutput {
            workspace: std::path::PathBuf::from("/w"),
            domains: vec![
                PromptDomain {
                    name: "eng".into(),
                    bullets: vec!["eng questions".into()],
                    preferred: false,
                    read_only: false,
                    reflect_open: 0,
                    hint: None,
                },
                PromptDomain {
                    name: "ops".into(),
                    bullets: vec!["ops questions".into()],
                    preferred: false,
                    read_only: false,
                    reflect_open: 0,
                    hint: None,
                },
                // A mounted row arrives with its server's own count.
                PromptDomain {
                    name: "ops-acme".into(),
                    bullets: vec!["acme ops".into()],
                    preferred: false,
                    read_only: false,
                    reflect_open: 4,
                    hint: None,
                },
            ],
            warnings: vec![],
            read_only: false,
            skills_tool: true,
            reserved_bytes: 0,
            places: Vec::new(),
        };
        annotate_reflection(&mut output, &BTreeMap::from([("eng".to_string(), 3u64)]));
        let text = render_text(&output);
        assert!(
            text.contains("- eng: eng questions (Reflection: 3 open items - call reflect)\n"),
            "{text}"
        );
        assert!(text.contains("- ops: ops questions\n"));
        assert!(
            text.contains("- ops-acme: acme ops (Reflection: 4 open items - call reflect)\n"),
            "a domain the map does not name keeps its count: {text}"
        );
        let json = render_json(&output);
        assert!(
            json.contains("\"reflect_open\":3") || json.contains("\"reflect_open\": 3"),
            "{json}"
        );
    }
}

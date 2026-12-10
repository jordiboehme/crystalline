//! Static verification: the rule engine behind `crystalline verify`.
//!
//! Runs with no database, no service, no network and no async runtime.
//! Every path given directly is treated as one Domain root (a `MANIFEST.md`
//! is expected at that root; its absence is rule `M001`, not a scan
//! failure). All `.md` files found recursively under a root (skipping
//! dotfiles and dot-directories) are parsed and checked against the full
//! rule catalog: `E` (format, plus `E009` on the domain's paths themselves),
//! `T` (temporal), `M` (manifest and configurable required-file structure),
//! `K` (skill engrams, their folders and the skills served), `L` (links),
//! `S` (schema conformance) and `Q` (quality).
//!
//! Severities are `Error`, `Warning` and `Info`. A domain's
//! `.crystalline.yaml` can override a rule's severity (including turning it
//! off); a value that is not a severity word, or a file that does not parse,
//! is reported as `M108` (a warning) and otherwise changes nothing. `--strict`
//! additionally promotes every rule whose default severity is `Warning` to
//! `Error`, `M108` included.
//!
//! `--team-repository` adds the rules for a repository a team shares through
//! GitHub (`M011`, `M012`, `M109`), which the domain's own settings cannot
//! lower, and puts `M010` out of their reach too; see the `team` module.

mod catalog;
mod domain_config;
mod format;
mod links;
mod manifest_rules;
mod quality;
mod report;
mod scanner;
mod schema_rules;
mod severity;
mod skill_rules;
mod team;
mod temporal;
mod util;

use std::path::Path;

use serde::Serialize;

use crate::engram::Engram;
use crate::parse::{BodyLine, body_lines};

pub use catalog::{VERIFY_RULES, VerifyRule, verify_rule};
pub use domain_config::{
    ConfigEdit, ConfigProblem, DOMAIN_CONFIG_FILE, DomainConfigLoad, EditedConfig, config_problems,
    edit_domain_config, load_domain_config,
};
pub use report::{Format, render, to_github, to_human, to_json};
pub use scanner::ScanError;
pub use severity::is_severity_word;

/// How much more a `type: source` engram may hold than the domain's token
/// budget allows an ordinary one.
///
/// A source engram is the place V105's own remedy tells a writer to put the
/// full text of something, so holding it to the budget that sent it there would
/// make the remedy trip the rule. Four times, and read by both rules that flag
/// oversized engrams - verify's `Q002` here and the index sweep's `V105` - so
/// the two cannot drift into flagging different sizes.
pub const SOURCE_BUDGET_FACTOR: usize = 4;

/// The budget an engram of `engram_type` is actually held to, given the budget
/// resolved for its file and domain.
///
/// `0` stays `0`: a budget of zero is an explicit opt-out of the rule, and
/// multiplying an opt-out would turn it into a very large budget instead.
pub fn effective_token_budget(engram_type: &str, budget: usize) -> usize {
    if budget == 0 {
        return 0;
    }
    if engram_type.eq_ignore_ascii_case("source") {
        budget.saturating_mul(SOURCE_BUDGET_FACTOR)
    } else {
        budget
    }
}

/// The severity of a verify [`Issue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Blocks CI: the exit code is 1 when any issue is at this level.
    Error,
    /// Reported but does not block CI on its own.
    Warning,
    /// Informational only.
    Info,
}

impl Severity {
    /// The single-letter tag used in human output (`E`, `W`, `I`).
    pub fn tag(self) -> &'static str {
        match self {
            Severity::Error => "E",
            Severity::Warning => "W",
            Severity::Info => "I",
        }
    }
}

/// One verify finding.
#[derive(Debug, Clone, Serialize)]
pub struct Issue {
    /// The file the issue was found in.
    pub path: std::path::PathBuf,
    /// The one-based source line, when the issue points at a specific line.
    /// Always present in the JSON schema, `null` when there is none, so the
    /// issue object shape never varies.
    pub line: Option<usize>,
    /// The rule id, for example `E002` or `Q004`.
    pub rule: &'static str,
    /// The resolved severity, after config overrides and `--strict`.
    pub severity: Severity,
    /// A human-readable message.
    pub message: String,
    /// A suggested fix, when one is available. Always present in the JSON
    /// schema, `null` when there is none.
    pub fix: Option<String>,
}

/// Aggregate counts for a [`VerifyReport`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    /// Number of `Error` issues.
    pub errors: usize,
    /// Number of `Warning` issues.
    pub warnings: usize,
    /// Number of `Info` issues.
    pub infos: usize,
    /// Number of markdown files scanned.
    pub files_scanned: usize,
    /// Number of Domain roots scanned.
    pub domains: usize,
}

/// The result of a verify run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct VerifyReport {
    /// Aggregate counts.
    pub summary: Summary,
    /// Every issue found, in no particular order.
    pub issues: Vec<Issue>,
}

impl VerifyReport {
    /// Exit code semantics: 0 when no errors are present, 1 otherwise. A
    /// scan failure (bad path, IO error) is a separate [`ScanError`], not
    /// represented here, and maps to exit code 2 at the CLI layer.
    pub fn exit_code(&self) -> i32 {
        if self.summary.errors > 0 { 1 } else { 0 }
    }
}

/// Options controlling a verify run.
#[derive(Debug, Clone, Default)]
pub struct VerifyOptions {
    /// Promote every rule whose default severity is `Warning` to `Error`.
    pub strict: bool,
    /// When set, applied to every scanned domain instead of discovering
    /// each domain's own `.crystalline.yaml`.
    pub config_override: Option<crate::config::DomainConfig>,
    /// Also run the team repository rules (`M011`, `M012`, `M109`): the
    /// checks for the repository of a domain shared through GitHub, where a
    /// Reflection must never be kept. Off by default, so plain verify of a
    /// local domain or a personal backup repository is unchanged.
    pub team_repository: bool,
}

/// Verify one or more paths. Each path given directly is treated as a
/// single Domain root; nested directories under it are scanned for markdown
/// files but are never themselves treated as separate Domain roots.
pub fn verify_paths<I, P>(paths: I, options: &VerifyOptions) -> Result<VerifyReport, ScanError>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    let domains = scanner::scan(paths, options)?;
    Ok(run_rules(&domains, options))
}

/// Run the temporal (`T`-family) rules against a single already-parsed
/// engram, returning its issues at their default severities. Backs the
/// `validate_engrams` tool, which loads engram content through the engine
/// rather than scanning a Domain root, so no `.crystalline.yaml` override and
/// no `--strict` promotion apply here; the engine passes the result through
/// [`apply_overrides`] with the domain's settings.
pub fn check_temporal(path: &Path, engram: &Engram) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut summary = Summary::default();
    let mut sink = Sink::new(&mut issues, &mut summary, None, false);
    temporal::check_engram(path, engram, &mut sink);
    issues
}

/// Run `E011` against a single already-parsed engram: warn about a
/// frontmatter key or value the metadata index cannot hold. Backs the
/// `validate_engrams` tool beside [`check_temporal`], with the same rules
/// about overrides: the engine passes the result through [`apply_overrides`].
pub fn check_index_limits(path: &Path, engram: &Engram) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut summary = Summary::default();
    let mut sink = Sink::new(&mut issues, &mut summary, None, false);
    format::check_index_limits(path, &engram.frontmatter, &mut sink);
    issues
}

/// Run `E012` against a single already-parsed engram: warn when its body
/// opens with a second frontmatter block. Backs the `validate_engrams` tool
/// beside [`check_index_limits`], with the same rules about overrides. The
/// parsed engram does not say where its body starts, so the issue names no
/// line.
pub fn check_second_block(path: &Path, engram: &Engram) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut summary = Summary::default();
    let mut sink = Sink::new(&mut issues, &mut summary, None, false);
    if crate::frontmatter::opens_with_frontmatter(&engram.body) {
        let keys = crate::frontmatter::split_frontmatter(engram.body.trim_start_matches('\n'))
            .and_then(|parts| crate::frontmatter::frontmatter_block(parts.yaml))
            .map(|mapping| {
                mapping
                    .keys()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        format::emit_second_block(path, None, &keys, &mut sink);
    }
    issues
}

/// One finding as a domain's settings and the `--strict` switch leave it: a
/// rule the domain's `.crystalline.yaml` sets `off` is dropped (`None`), a
/// severity word re-ranks it, a word verify does not know leaves its default,
/// and `--strict` then promotes a warning-default rule to an error.
///
/// The one place the override rule lives. `crystalline verify` reaches it
/// through every `Sink::emit`, and the engine and the HTTP dry run through
/// [`apply_overrides`], so the three cannot disagree about a domain's file.
/// `issue.severity` is read as the rule's default.
pub fn effective_issue(
    mut issue: Issue,
    verify: Option<&crate::config::VerifyConfig>,
    strict: bool,
) -> Option<Issue> {
    issue.severity = severity::resolve(issue.rule, issue.severity, verify, strict)?;
    Some(issue)
}

/// A raw finding list under a domain's overrides: [`effective_issue`] over
/// each one, with no `--strict` promotion (that switch is
/// `crystalline verify`'s alone).
pub fn apply_overrides(
    issues: Vec<Issue>,
    verify: Option<&crate::config::VerifyConfig>,
) -> Vec<Issue> {
    issues
        .into_iter()
        .filter_map(|issue| effective_issue(issue, verify, false))
        .collect()
}

/// The dialect findings (`Q006`-`Q008`) of a write receipt under a domain's
/// overrides, the way validate reports them: a rule the domain turned off is
/// dropped and a re-levelled one carries its new severity.
pub fn markdown_findings_under(
    findings: Vec<crate::markdown::MarkdownFinding>,
    verify: Option<&crate::config::VerifyConfig>,
) -> Vec<crate::markdown::MarkdownFinding> {
    findings
        .into_iter()
        .filter_map(|mut f| {
            f.severity = severity::resolve(f.code, f.severity, verify, false)?;
            Some(f)
        })
        .collect()
}

/// Run the single-document rule families - format (`E`), temporal (`T`) and
/// the Markdown dialect quality rules (`Q006`-`Q008`) - over one in-memory
/// markdown text, without touching a filesystem or writing anything. Backs
/// the HTTP validation dry-run, so editors and agents get the same findings
/// `crystalline verify` would raise for these families. Link, manifest,
/// schema and the other quality rules need a whole domain for context and
/// are deliberately not run here, and `T006` is dropped from the temporal
/// results below for the same reason - see that filter for why. A MANIFEST
/// is linted like any other text: Fluid renders it on the domain home.
///
/// Like [`check_temporal`]: no `.crystalline.yaml` override and no `--strict`
/// promotion apply here; a caller with a domain's settings passes the result
/// through [`apply_overrides`].
pub fn check_document(domain: &str, rel_path: &Path, source: &str) -> Vec<Issue> {
    let file = scanner::scanned_file_from_source(rel_path, source);
    let mut issues = Vec::new();
    let mut summary = Summary::default();
    let mut sink = Sink::new(&mut issues, &mut summary, None, false);
    format::check(&file, domain, &mut sink);

    // Temporal issues land in a side buffer first so `T006` ("missing
    // `generated`") can be dropped before it reaches the caller. Write
    // provenance is stamped by the write pipeline (`touch_generated`) at
    // save time, not by anything this function can see - it has no notion
    // of "has this gone through the write pipeline yet", the same missing
    // context that already rules out the link, manifest, schema and quality
    // families here. Without the filter, every freshly authored document
    // shown to a dry-run before its first save - exactly what the editor's
    // /validate panel does on every keystroke - would draw a spurious
    // provenance warning. `temporal::check` itself is untouched and stays
    // strict for real on-disk files scanned by `crystalline verify`.
    let mut temporal_issues = Vec::new();
    let mut temporal_summary = Summary::default();
    let mut temporal_sink = Sink::new(&mut temporal_issues, &mut temporal_summary, None, false);
    temporal::check(&file, &mut temporal_sink);
    issues.extend(
        temporal_issues
            .into_iter()
            .filter(|issue| issue.rule != "T006"),
    );

    // The rich Markdown dialect (Q006-Q008), so the editor's findings rail
    // hears about an unknown status colour or callout kind as it types.
    for f in crate::markdown::lint_engram_source(source) {
        let mut sink = Sink::new(&mut issues, &mut summary, None, false);
        sink.emit(rel_path, Some(f.line), f.code, f.severity, f.message, None);
    }

    issues
}

/// Run the MANIFEST rules over one MANIFEST text, without scanning a domain:
/// `M002`-`M010`, `M013`, `M014`, `M101`-`M104`, `M106` and `M107`, plus `M105` when `root`
/// names the domain folder its provisioned folders are looked up in.
///
/// Backs the edit and write receipts, which report what a change did to a
/// MANIFEST at the moment it lands rather than waiting for somebody to run
/// validate: an empty `## When to Use` or a doubled heading breaks routing
/// quietly, and the agent that caused it is the one that can fix it right
/// away. It is the same code `crystalline verify` runs over a scanned
/// MANIFEST, so the receipt and validate cannot disagree about a text.
///
/// `path` is what each [`Issue::path`] carries. `verify` is the domain's
/// `.crystalline.yaml` `verify` block, when it has one, so a rule the domain
/// turned off or re-levelled comes out here the way it does in validate;
/// `None` reports every rule at its default severity. There is no `--strict`
/// promotion. `M001` (the MANIFEST is missing) is never raised, since a text
/// in hand exists, and a text that does not parse raises nothing: the parse
/// failure is the format rules' finding, not a MANIFEST one.
pub fn check_manifest_source(
    path: &Path,
    source: &str,
    root: Option<&Path>,
    verify: Option<&crate::config::VerifyConfig>,
) -> Vec<Issue> {
    let Ok(engram) = crate::parse::parse_engram(source) else {
        return Vec::new();
    };
    let mut issues = Vec::new();
    let mut summary = Summary::default();
    let mut sink = Sink::new(&mut issues, &mut summary, verify, false);
    manifest_rules::check_manifest_text(path, source, &engram, root, &mut sink);
    issues
}

/// Report paths are part of the stable output schema and must be identical
/// on every platform, so they always use forward slashes.
pub(crate) fn forward_slashes(path: &Path) -> std::path::PathBuf {
    if std::path::MAIN_SEPARATOR == '/' {
        path.to_path_buf()
    } else {
        std::path::PathBuf::from(
            path.to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
        )
    }
}

/// Routes resolved issues into the shared issue list and summary tally,
/// applying config overrides and `--strict` promotion at the point of
/// emission so every rule module has a single, consistent way to report a
/// finding.
pub(crate) struct Sink<'a> {
    issues: &'a mut Vec<Issue>,
    summary: &'a mut Summary,
    verify_cfg: Option<&'a crate::config::VerifyConfig>,
    strict: bool,
    /// Rules the domain's own settings do not reach in this run: `M010` in a
    /// team repository, so a pull request cannot misspell the team marker
    /// and turn off the finding about it in the same change.
    fixed: &'static [&'static str],
}

impl<'a> Sink<'a> {
    fn new(
        issues: &'a mut Vec<Issue>,
        summary: &'a mut Summary,
        verify_cfg: Option<&'a crate::config::VerifyConfig>,
        strict: bool,
    ) -> Sink<'a> {
        Sink {
            issues,
            summary,
            verify_cfg,
            strict,
            fixed: &[],
        }
    }

    /// This sink, with `rules` out of reach of the domain's settings.
    fn with_fixed(mut self, rules: &'static [&'static str]) -> Sink<'a> {
        self.fixed = rules;
        self
    }

    /// Emit a finding at its rule's default severity. Resolves the
    /// effective severity (config override, then `--strict` promotion) and
    /// drops the issue entirely when the rule is configured `off`.
    pub(crate) fn emit(
        &mut self,
        path: &Path,
        line: Option<usize>,
        rule: &'static str,
        default_severity: Severity,
        message: impl Into<String>,
        fix: Option<String>,
    ) {
        let raw = Issue {
            path: forward_slashes(path),
            line,
            rule,
            severity: default_severity,
            message: message.into(),
            fix,
        };
        let verify_cfg = if self.fixed.contains(&rule) {
            None
        } else {
            self.verify_cfg
        };
        let Some(issue) = effective_issue(raw, verify_cfg, self.strict) else {
            return;
        };
        match issue.severity {
            Severity::Error => self.summary.errors += 1,
            Severity::Warning => self.summary.warnings += 1,
            Severity::Info => self.summary.infos += 1,
        }
        self.issues.push(issue);
    }
}

fn run_rules(domains: &[scanner::Domain], options: &VerifyOptions) -> VerifyReport {
    let domain_names: std::collections::BTreeSet<&str> =
        domains.iter().map(|d| d.name.as_str()).collect();
    let lookup = links::build_lookup(domains);

    let mut issues = Vec::new();
    let mut summary = Summary {
        files_scanned: domains.iter().map(|d| d.files.len()).sum(),
        domains: domains.len(),
        ..Default::default()
    };

    // The names each domain serves, aligned with `domains`, for the skill
    // rules that need every checked domain at once.
    let mut served: Vec<Vec<String>> = Vec::with_capacity(domains.len());
    for domain in domains {
        // The team repository rules first, through a sink that reads no
        // domain settings: a `.crystalline.yaml` in the very change they
        // guard must not be able to turn them off.
        if options.team_repository {
            let mut sink = Sink::new(&mut issues, &mut summary, None, options.strict);
            team::check(domain, &mut sink);
        }
        let mut sink = Sink::new(
            &mut issues,
            &mut summary,
            domain.config.verify.as_ref(),
            options.strict,
        )
        .with_fixed(if options.team_repository {
            &["M010"]
        } else {
            &[]
        });
        // The domain's own settings first: a severity word verify does not
        // know, or a file that does not parse, silently took an override
        // away. One `M108` per problem, against the file itself.
        let config_path = domain.root.join(DOMAIN_CONFIG_FILE);
        for problem in &domain.config_problems {
            sink.emit(
                &config_path,
                None,
                "M108",
                Severity::Warning,
                problem.message.clone(),
                problem.fix.clone(),
            );
        }
        manifest_rules::check(domain, &mut sink);
        schema_rules::check(domain, &mut sink);
        format::check_domain(domain, &mut sink);
        served.push(skill_rules::check(domain, &mut sink));

        // Tokenize each file's body once here, aligned by index with
        // `domain.files`, and share the slice with the L- and Q-family rules
        // below rather than have each rule (four call sites total: one in
        // links.rs, three in quality.rs) retokenize the same body on its own.
        let file_lines: Vec<Vec<BodyLine>> = domain
            .files
            .iter()
            .map(|f| match &f.parsed {
                Ok(engram) => body_lines(&engram.body, util::body_line_start(&f.source)),
                Err(_) => Vec::new(),
            })
            .collect();

        links::check(domain, &domain_names, &lookup, &file_lines, &mut sink);
        for (file, lines) in domain.files.iter().zip(&file_lines) {
            format::check(file, &domain.name, &mut sink);
            temporal::check(file, &mut sink);
            quality::check(file, domain, lines, &mut sink);
        }
    }

    for finding in skill_rules::check_across(domains, &served) {
        let domain = &domains[finding.domain];
        Sink::new(
            &mut issues,
            &mut summary,
            domain.config.verify.as_ref(),
            options.strict,
        )
        .emit(
            &domain.root,
            None,
            finding.rule,
            finding.severity,
            finding.message,
            finding.fix,
        );
    }

    VerifyReport { summary, issues }
}

#[cfg(test)]
mod check_document_tests {
    use super::*;
    use std::path::Path;

    const GOOD: &str = "---\ntype: engram\ntitle: Alpha\npermalink: alpha\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Alpha\n\nA body.\n";

    #[test]
    fn a_well_formed_document_has_no_findings() {
        assert!(check_document("eng", Path::new("alpha.md"), GOOD).is_empty());
    }

    #[test]
    fn a_parse_failure_is_a_finding_not_a_panic() {
        let issues = check_document("eng", Path::new("broken.md"), "no frontmatter at all");
        assert!(!issues.is_empty());
        assert!(
            issues.iter().any(|i| i.severity == Severity::Error),
            "an unparseable document is a hard error"
        );
        assert!(issues.iter().all(|i| i.path == Path::new("broken.md")));
    }

    #[test]
    fn temporal_rules_run_over_the_document() {
        // valid_to before valid_from is the classic T-family finding.
        let bad = GOOD.replace(
            "status: stable",
            "status: stable\nvalid_from: 2026-06-01\nvalid_to: 2026-01-01",
        );
        let issues = check_document("eng", Path::new("alpha.md"), &bad);
        assert!(
            issues.iter().any(|i| i.rule.starts_with('T')),
            "expected a temporal finding, got {issues:?}"
        );
    }

    #[test]
    fn a_fresh_document_with_no_provenance_draws_no_t006() {
        // GOOD carries no `generated` and no legacy `timestamp`: on disk that
        // is a T006 warning, but a document handed to the dry-run has not
        // gone through the write pipeline that stamps provenance, so T006
        // must not fire here.
        let issues = check_document("eng", Path::new("alpha.md"), GOOD);
        assert!(
            issues.iter().all(|i| i.rule != "T006"),
            "expected no T006 finding, got {issues:?}"
        );
    }
}

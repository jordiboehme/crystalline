//! M-family rules: the MANIFEST and configurable required-file structure.
//!
//! `MANIFEST.md` is checked with a hardcoded shape (`## Scope` and
//! `## When to Use`, `M001`-`M004`, `M101`-`M103`), plus the frontmatter
//! switches it declares (`M006`, `M007`, `M008`, `M009`, `M010`, `M013`, `M014`). Every entry under a
//! domain's `.crystalline.yaml` `verify.required_files` is checked with the
//! same rule ids against its own configured sections, so a domain can apply
//! the identical structural checks to any other file it wants enforced (a
//! glossary, a runbook index, and so on).

use std::path::Path;

use indexmap::IndexMap;

use crate::config::registration::validate_domain_name;
use crate::engram::{Engram, Heading};
use crate::manifest::{
    DOMAIN_NAME_KEY, EVOLVE_HOME_KEY, GENERATED_INDEXES_KEY, GeneratedIndexes, Manifest,
    PROVISIONING_KEY, ProblemKind, ProvisioningDefault, ProvisioningSection, READ_ONLY_KEY,
    ReadOnly, SHARING_KEY, Sharing, TEAM_KEY, TagAliasSection, TeamForge, in_root_artifact_dirs,
    validate_evolve_home,
};

use super::scanner::Domain;
use super::{Severity, Sink};

const DEFAULT_MAX_BULLET_LENGTH: usize = 180;

pub(crate) fn check(domain: &Domain, sink: &mut Sink) {
    check_manifest(domain, sink);

    if let Some(verify_cfg) = &domain.config.verify {
        for rf in &verify_cfg.required_files {
            check_required_file(domain, rf, sink);
        }
    }
}

fn check_manifest(domain: &Domain, sink: &mut Sink) {
    let manifest_path = domain.root.join("MANIFEST.md");
    let Some(idx) = domain.manifest_index else {
        sink.emit(
            &manifest_path,
            None,
            "M001",
            Severity::Error,
            "MANIFEST.md is missing",
            Some("create a MANIFEST.md at the domain root with `type: manifest`".into()),
        );
        return;
    };
    let file = &domain.files[idx];
    let Ok(engram) = &file.parsed else { return };
    check_manifest_text(&file.path, &file.source, engram, Some(&domain.root), sink);
}

/// Every MANIFEST rule that reads the MANIFEST's own text, over one parsed
/// MANIFEST: `M002`-`M010`, `M013`, `M014`, `M101`-`M104`, `M106`, `M107`, and `M105` when
/// `root` names a folder to look in.
///
/// The one body both callers share, so what validate reports about a
/// MANIFEST and what an edit receipt reports about the MANIFEST it just
/// changed can never disagree: [`check_manifest`] runs it over the file a
/// scan found, [`super::check_manifest_source`] over a text in hand. `M001`
/// (the file is missing) stays with the scan, since a text in hand exists.
///
/// `root` is the domain folder, for the one rule that looks at the disk
/// rather than the text - `M105`, a provisioned folder that does not exist.
/// `None` skips it: a draft, a live co-editing document or a virtual domain
/// has no folder the text describes, and a rule that stats paths is a claim
/// about a disk, not about the text.
pub(crate) fn check_manifest_text(
    path: &Path,
    source: &str,
    engram: &Engram,
    root: Option<&Path>,
    sink: &mut Sink,
) {
    if engram.frontmatter.engram_type != "manifest" {
        sink.emit(
            path,
            None,
            "M002",
            Severity::Error,
            format!(
                "MANIFEST.md must have `type: manifest`, found `{}`",
                engram.frontmatter.engram_type
            ),
            None,
        );
    }

    let manifest = Manifest::from_engram(engram, source);
    for missing in manifest.missing_required_sections() {
        sink.emit(
            path,
            None,
            "M003",
            Severity::Error,
            format!("MANIFEST.md is missing the required `## {missing}` section"),
            None,
        );
    }

    for name in ["Scope", "When to Use"] {
        if let Some(bullets) = manifest.sections.get(&section_key(name))
            && bullets.is_empty()
        {
            sink.emit(
                path,
                None,
                "M004",
                Severity::Error,
                format!("`## {name}` has no top-level bullets"),
                None,
            );
        }
    }

    if manifest.when_to_use().is_empty() && !manifest.scope().is_empty() {
        sink.emit(
            path,
            None,
            "M101",
            Severity::Warning,
            "`## When to Use` is empty; routing falls back to `## Scope`",
            Some("add bullets to `## When to Use` directly".into()),
        );
    }

    for bullets in manifest.sections.values() {
        for bullet in bullets {
            if bullet.chars().count() > DEFAULT_MAX_BULLET_LENGTH {
                sink.emit(
                    path,
                    None,
                    "M102",
                    Severity::Warning,
                    format!(
                        "bullet exceeds {DEFAULT_MAX_BULLET_LENGTH} characters: `{}...`",
                        truncate(bullet, 40)
                    ),
                    None,
                );
            }
        }
    }

    if let Some(section) = manifest.provisioning() {
        check_provisioning(&section, path, root, sink);
    }

    if let Some(section) = manifest.tag_aliases() {
        check_tag_aliases(&section, path, sink);
    }

    // `M006`: a `generated_indexes` value that spells neither policy. It is an
    // error rather than a warning because the domain is not doing what its
    // MANIFEST says: an unrecognized value is read as `local`, the safe side,
    // so a typo silently stops the listings travelling rather than silently
    // starting to publish them. Saying so is the only way the owner finds out.
    if let Some(declared) = manifest.declared_generated_indexes()
        && GeneratedIndexes::parse(declared).is_none()
    {
        sink.emit(
            path,
            None,
            "M006",
            Severity::Error,
            format!(
                "`{GENERATED_INDEXES_KEY}: {declared}` is neither `{}` nor `{}`",
                GeneratedIndexes::Local.as_str(),
                GeneratedIndexes::Shared.as_str()
            ),
            Some(format!(
                "read as `{}`, so the generated index files stay on this machine; write `{}` to let them travel with the domain",
                GeneratedIndexes::Local.as_str(),
                GeneratedIndexes::Shared.as_str()
            )),
        );
    }

    // `M007`: a `sharing` value that spells neither policy. An error for the
    // reason `M006` is: the domain is not doing what its MANIFEST says. An
    // unrecognized value is read as `proposal`, the reviewed side, so a typo
    // silently keeps the review step rather than silently removing it - and
    // saying so is the only way the owner finds out.
    if let Some(declared) = manifest.declared_sharing()
        && Sharing::parse(declared).is_none()
    {
        sink.emit(
            path,
            None,
            "M007",
            Severity::Error,
            format!(
                "`{SHARING_KEY}: {declared}` is neither `{}` nor `{}`",
                Sharing::Proposal.as_str(),
                Sharing::Direct.as_str()
            ),
            Some(format!(
                "read as `{}`, so shares still open a proposal for review; write `{}` to commit straight to the branch",
                Sharing::Proposal.as_str(),
                Sharing::Direct.as_str()
            )),
        );
    }

    // `M008`: a `domain_name` declaration that cannot name a domain, whether
    // because it was written as something other than text (a number, a
    // boolean, `null`, a list or a mapping) or because it fails
    // `validate_domain_name`. An error, not a warning, because the domain's
    // canonical name is exactly what content addresses it by: a value that
    // does not stick is a promise the MANIFEST cannot keep, not a cosmetic
    // slip. It is ignored at runtime rather than obeyed on the safe side,
    // since there is no safe stand-in name to fall back to - the domain
    // simply keeps whatever name it already has locally.
    if let Some(declared) = manifest.declared_domain_name()
        && manifest.domain_name().is_none()
    {
        let reason = if manifest.domain_name_is_string() {
            // `domain_name()` is `None` and this was declared as text, so
            // `validate_domain_name` must have rejected it.
            validate_domain_name(declared)
                .err()
                .unwrap_or_else(|| "it is not a valid domain name".to_string())
        } else {
            "it is not a text value".to_string()
        };
        sink.emit(
            path,
            None,
            "M008",
            Severity::Error,
            format!("`{DOMAIN_NAME_KEY}: {declared}` cannot name a domain: {reason}"),
            Some(
                "ignored until fixed; write a quoted name of letters, digits, hyphens, \
                 underscores and dots, for example domain_name: 'platform'"
                    .to_string(),
            ),
        );
    }

    // `M009`: a `read_only` value that spells neither switch. An error for the
    // reason `M006` is: the domain is not doing what its MANIFEST says. An
    // unrecognized value is read as `off`, so the domain still takes changes,
    // and saying so is the only way the owner finds out.
    if let Some(declared) = manifest.declared_read_only()
        && ReadOnly::parse(declared).is_none()
    {
        sink.emit(
            path,
            None,
            "M009",
            Severity::Error,
            format!(
                "`{READ_ONLY_KEY}: {declared}` is neither `{}` nor `{}`",
                ReadOnly::Off.as_str(),
                ReadOnly::On.as_str()
            ),
            Some(format!(
                "read as `{}`, so the domain still takes changes; write `{}` to make it read-only",
                ReadOnly::Off.as_str(),
                ReadOnly::On.as_str()
            )),
        );
    }

    // `M010`: a `team` value that names no forge Crystalline knows. An error
    // for the reason `M006` is: the domain is not doing what its MANIFEST
    // says. An unknown value is read as absent, so the guard that keeps a
    // team domain's Reflection at its home does not apply to this copy, and
    // saying so is the only way the owner finds out.
    if let Some(declared) = manifest.declared_team()
        && TeamForge::parse(declared).is_none()
    {
        sink.emit(
            path,
            None,
            "M010",
            Severity::Error,
            format!(
                "`{TEAM_KEY}: {declared}` is not `{}`",
                TeamForge::GitHub.as_str()
            ),
            Some(format!(
                "read as absent, so this domain is not treated as a team domain; write `{TEAM_KEY}: {}`, or remove the line and the next share from an instance connected to the domain adds it",
                TeamForge::GitHub.as_str()
            )),
        );
    }

    // `M013`: an `evolve_home` that is not a server address in the spelling
    // the server writes its own. An error for the reason `M006` is: it reads
    // as absent, so every clone of a team domain may run a scheduled evolve,
    // which is exactly what the key is there to stop.
    if let Some(declared) = manifest.declared_evolve_home()
        && let Err(why) = validate_evolve_home(declared)
    {
        sink.emit(
            path,
            None,
            "M013",
            Severity::Error,
            format!(
                "`{EVOLVE_HOME_KEY}: {declared}` cannot be the home of this domain's scheduled evolve: {why}"
            ),
            Some(
                "read as absent, so every clone of this team domain may run a scheduled evolve; remove the line, and the next scheduled evolve run at the team server fills it in"
                    .to_string(),
            ),
        );
    }

    // `M014`: a `provisioning` value that spells neither switch. An error for
    // the reason `M006` is: the domain is not doing what its MANIFEST says. An
    // unrecognized value is read as `ask`, so a typo never installs anything,
    // and saying so is the only way the owner finds out.
    if let Some(declared) = manifest.declared_provisioning_default()
        && ProvisioningDefault::parse(declared).is_none()
    {
        sink.emit(
            path,
            None,
            "M014",
            Severity::Error,
            format!(
                "`{PROVISIONING_KEY}: {declared}` is neither `{}` nor `{}`",
                ProvisioningDefault::Ask.as_str(),
                ProvisioningDefault::Allow.as_str()
            ),
            Some(format!(
                "read as `{}`, so nothing installs until each person decides; write `{}` to allow what the domain ships for everybody who made no decision",
                ProvisioningDefault::Ask.as_str(),
                ProvisioningDefault::Allow.as_str()
            )),
        );
    }

    check_duplicate_h2(&engram.headings, path, sink);
}

/// The `## Provisioning` rules. Parse problems route to a rule by their
/// [`ProblemKind`] so no message text is matched: an invalid path is an error
/// (`M005`, never provisioned), an unknown type is a warning (`M104`) and a
/// malformed or duplicate bullet is a warning (`M106`). `M105` then warns about
/// a valid decl whose in-root folder is missing on disk, when there is a
/// `root` to look in (see [`check_manifest_text`]).
fn check_provisioning(
    section: &ProvisioningSection,
    path: &Path,
    root: Option<&Path>,
    sink: &mut Sink,
) {
    for problem in &section.problems {
        let (rule, severity) = match problem.kind {
            ProblemKind::InvalidPath => ("M005", Severity::Error),
            ProblemKind::UnknownType => ("M104", Severity::Warning),
            ProblemKind::Malformed | ProblemKind::DuplicateType => ("M106", Severity::Warning),
        };
        sink.emit(
            path,
            None,
            rule,
            severity,
            format!("`## Provisioning`: {}", problem.reason),
            None,
        );
    }

    // Only in-root decls are disk-checked. An out-of-root decl (`../skills`) is
    // deliberately not checked here: for a team domain the local working tree
    // legitimately lacks it, since a state-dir mirror provides the folder, so a
    // disk check would warn spuriously. `in_root_artifact_dirs` is the single
    // source that decides in-root membership, shared with the scan exclusion.
    let Some(root) = root else { return };
    for dir in in_root_artifact_dirs(root) {
        if !dir.exists() {
            let shown = dir.strip_prefix(root).unwrap_or(&dir).display();
            sink.emit(
                path,
                None,
                "M105",
                Severity::Warning,
                format!("`## Provisioning`: declared folder `{shown}` does not exist"),
                None,
            );
        }
    }
}

/// The `## Tag Aliases` rules. Every parse problem - a malformed bullet, a
/// self alias, a duplicate alias, a non-canonical target or a chained alias -
/// is one `M107` warning carrying the problem's own reason, so no message text
/// is matched. Overlong bullets are already covered by `M102` across every
/// section, so this rule adds nothing there.
fn check_tag_aliases(section: &TagAliasSection, path: &std::path::Path, sink: &mut Sink) {
    for problem in &section.problems {
        sink.emit(
            path,
            None,
            "M107",
            Severity::Warning,
            format!("`## Tag Aliases`: {}", problem.reason),
            None,
        );
    }
}

fn check_required_file(domain: &Domain, rf: &crate::config::RequiredFile, sink: &mut Sink) {
    let abs = domain.root.join(&rf.path);
    let found = domain
        .files
        .iter()
        .find(|f| f.rel_path == std::path::Path::new(&rf.path));
    let Some(file) = found else {
        sink.emit(
            &abs,
            None,
            "M001",
            Severity::Error,
            format!("required file `{}` is missing", rf.path),
            None,
        );
        return;
    };
    let Ok(engram) = &file.parsed else { return };

    if rf.require_frontmatter == Some(true) && !engram.has_frontmatter_fields() {
        sink.emit(
            &file.path,
            None,
            "M002",
            Severity::Error,
            format!("`{}` must carry frontmatter", rf.path),
            None,
        );
    }

    let manifest = Manifest::from_engram(engram, &file.source);
    for required in &rf.required_sections {
        if !manifest.sections.contains_key(&section_key(required)) {
            sink.emit(
                &file.path,
                None,
                "M003",
                Severity::Error,
                format!(
                    "`{}` is missing the required `## {required}` section",
                    rf.path
                ),
                None,
            );
        }
    }

    for (name, rule) in &rf.sections {
        let bullets = manifest
            .sections
            .get(&section_key(name))
            .cloned()
            .unwrap_or_default();
        let min = rule.min_top_level_bullets.unwrap_or(0);
        if bullets.len() < min {
            let fallback_ok = rule.fallback_section.as_ref().is_some_and(|fb| {
                manifest
                    .sections
                    .get(&section_key(fb))
                    .is_some_and(|b| b.len() >= min)
            });
            if fallback_ok {
                sink.emit(
                    &file.path,
                    None,
                    "M101",
                    Severity::Warning,
                    format!(
                        "`## {name}` in `{}` falls back to `## {}`",
                        rf.path,
                        rule.fallback_section.clone().unwrap_or_default()
                    ),
                    None,
                );
            } else {
                sink.emit(
                    &file.path,
                    None,
                    "M004",
                    Severity::Error,
                    format!(
                        "`## {name}` in `{}` has {}, needs at least {min}",
                        rf.path,
                        crate::text::plural(bullets.len(), "bullet", "bullets")
                    ),
                    None,
                );
            }
        }
        let max_len = rule.max_bullet_length.unwrap_or(DEFAULT_MAX_BULLET_LENGTH);
        for bullet in &bullets {
            if bullet.chars().count() > max_len {
                sink.emit(
                    &file.path,
                    None,
                    "M102",
                    Severity::Warning,
                    format!(
                        "bullet in `## {name}` of `{}` exceeds {max_len} characters",
                        rf.path
                    ),
                    None,
                );
            }
        }
    }

    check_duplicate_h2(&engram.headings, &file.path, sink);
}

fn check_duplicate_h2(headings: &[Heading], path: &std::path::Path, sink: &mut Sink) {
    let mut seen: IndexMap<String, usize> = IndexMap::new();
    for h in headings {
        if h.level != 2 {
            continue;
        }
        let key = section_key(&h.text);
        if let Some(&first_line) = seen.get(&key) {
            sink.emit(
                path,
                Some(h.line),
                "M103",
                Severity::Warning,
                format!(
                    "duplicate `## {}` heading (first seen at line {first_line})",
                    h.text
                ),
                None,
            );
        } else {
            seen.insert(key, h.line);
        }
    }
}

fn section_key(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect()
    }
}

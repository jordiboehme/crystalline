//! The skill rules (`K`): skill engrams, their folders under
//! `assets/skills/`, name clashes and the number of skills served.
//!
//! [`check`] runs per domain and returns the names the domain serves;
//! [`check_across`] runs once over every checked domain for the two rules
//! that need all of them (`K007`, `K010`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use super::{Severity, Sink, scanner};
use crate::attachment::{indexed_asset_path, is_under_assets};
use crate::config::DomainEntry;
use crate::layout::slash_rel;
use crate::provision::skill_folders;
use crate::served_skill::{over_skill_limits, skills_roots};
use crate::skill_engram::{
    DEFAULT_SKILL_ENGRAM_FOLDER, SkillEngram, SkillFolder, is_served_status, skill_file_of_asset,
    skill_folder_spelling,
};
use crate::time::{Day, today_utc};

/// The most skills the checked domains may serve together, built-ins
/// included, before `K007`: the same limit doctor warns above.
pub(crate) const SERVED_SKILL_LIMIT: usize = crate::skill_count::MCP_SKILLS_PER_SERVER;

/// The file a folder skill opens with; never an engram.
const SKILL_MD: &str = "SKILL.md";

/// One holder of a skill name in a domain: where a `K006` is reported and
/// how a later holder names it.
struct Holder {
    name: String,
    path: PathBuf,
    label: String,
}

/// Check one domain's skills (`K001` to `K006`, `K008`, `K009`) and return
/// the names of the skills it serves, each once: the skill engrams
/// [`SkillEngram::is_servable`] accepts and the folder skills of every
/// skills root its MANIFEST declares.
pub(crate) fn check(domain: &scanner::Domain, sink: &mut Sink) -> Vec<String> {
    let today = today_utc();
    let mut served = Vec::new();
    let mut holders = Vec::new();

    for file in &domain.files {
        let rel = file.rel_path.to_string_lossy();
        let Some(engram) = SkillEngram::from_source(&rel, &file.source) else {
            continue;
        };
        let findings = engram.findings();
        for finding in &findings {
            sink.emit(
                &file.path,
                None,
                finding.code,
                key_severity(finding.code),
                finding.message.clone(),
                None,
            );
        }
        let name = engram
            .name
            .as_deref()
            .filter(|name| !name.trim().is_empty());
        if findings.is_empty() {
            if is_served_status(&engram.status, engram.valid_to, today) {
                push_once(&mut served, name.unwrap_or_default());
            } else {
                sink.emit(
                    &file.path,
                    None,
                    "K009",
                    Severity::Info,
                    unserved_reason(&engram, today),
                    None,
                );
            }
        }
        if let Some(name) = name {
            holders.push(Holder {
                name: name.to_string(),
                path: file.path.clone(),
                label: format!("`{}`", rel.replace('\\', "/")),
            });
        }
    }

    // A skill engram inside a provisioned folder is `K008` and is never
    // indexed; a folder only it names is that finding's business, not
    // `K004`'s as well.
    let unindexed = check_provisioned_folders(&domain.root, sink);
    let owners: BTreeSet<&str> = holders.iter().map(|h| h.name.as_str()).collect();
    check_asset_folders(&domain.root, &owners, &unindexed, sink);

    // Verify is the machine owner's check, so every declared root counts,
    // also one outside the domain.
    let entry = DomainEntry::file(domain.root.clone());
    let mut notices = Vec::new();
    for root in skills_roots(&domain.name, &entry) {
        for (name, _) in skill_folders(&root, None, &mut notices) {
            // A root declared with `..` reads as the folder it names.
            let path = lexical(&root.join(&name));
            push_once(&mut served, &name);
            holders.push(Holder {
                label: format!(
                    "the skill folder `{}`",
                    crate::verify::forward_slashes(&path).display()
                ),
                name,
                path,
            });
        }
    }

    // Keyed by the name in lowercase: `Foo` and `foo` read the one folder
    // `assets/skills/foo/` on a disk that folds letter case, so they clash.
    let mut first: BTreeMap<String, &Holder> = BTreeMap::new();
    for holder in &holders {
        let key = holder.name.to_ascii_lowercase();
        match first.get(&key) {
            Some(earlier) => sink.emit(
                &holder.path,
                None,
                "K006",
                Severity::Error,
                format!(
                    "skill name `{}` is already used by {} in this domain: a domain serves each skill name once",
                    holder.name, earlier.label
                ),
                Some("rename one of the two skills".to_string()),
            ),
            None => {
                first.insert(key, holder);
            }
        }
    }

    served
}

/// A finding of [`check_across`], reported against the root of the domain
/// at index `domain`, through that domain's sink so its settings apply.
pub(crate) struct AcrossFinding {
    pub domain: usize,
    pub rule: &'static str,
    pub severity: Severity,
    pub message: String,
    pub fix: Option<String>,
}

/// The two rules over every checked domain together, given the served
/// names [`check`] returned for each: `K010` once per name a later domain
/// serves again, against that domain, and `K007` once, against the first
/// domain, when the domains and the built-in skills serve more than
/// [`SERVED_SKILL_LIMIT`]. `K007` goes through the first domain's sink, so
/// that domain's rule settings decide its severity (the catalog says so).
pub(crate) fn check_across(
    domains: &[scanner::Domain],
    served: &[Vec<String>],
) -> Vec<AcrossFinding> {
    let mut out = Vec::new();
    let mut first_domain: BTreeMap<&str, &str> = BTreeMap::new();
    for (index, (domain, names)) in domains.iter().zip(served).enumerate() {
        for name in names {
            match first_domain.get(name.as_str()) {
                Some(earlier) if *earlier != domain.name => out.push(AcrossFinding {
                    domain: index,
                    rule: "K010",
                    severity: Severity::Warning,
                    message: format!(
                        "skill `{name}` is also served by domain `{earlier}`: an agent sees it twice, as `{earlier}/{name}` and `{}/{name}`, and as files each copy gets its domain's name in front",
                        domain.name
                    ),
                    fix: Some("rename one of the two skills, or retire one".to_string()),
                }),
                Some(_) => {}
                None => {
                    first_domain.insert(name, &domain.name);
                }
            }
        }
    }

    let built_ins = crate::served_skill::built_in_skills().len();
    let total = served.iter().map(Vec::len).sum::<usize>() + built_ins;
    if total <= SERVED_SKILL_LIMIT || domains.is_empty() {
        return out;
    }
    let mut ranked: Vec<(&str, usize)> = domains
        .iter()
        .zip(served)
        .filter(|(_, names)| !names.is_empty())
        .map(|(domain, names)| (domain.name.as_str(), names.len()))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    ranked.truncate(3);
    let most = ranked
        .iter()
        .map(|(name, count)| format!("`{name}` ({count})"))
        .collect::<Vec<_>>()
        .join(", ");
    out.push(AcrossFinding {
        domain: 0,
        rule: "K007",
        severity: Severity::Warning,
        message: format!(
            "the checked domains serve {total} skills with the {built_ins} built-in ones, more than the {SERVED_SKILL_LIMIT} an agent should see; most come from {most}"
        ),
        fix: Some("retire skills that are no longer needed".to_string()),
    });
    out
}

/// The severity of a key finding: a missing key (`K001`) is an error, so
/// CI fails on an incomplete skill engram; a malformed one (`K002`, `K003`)
/// is a warning.
fn key_severity(code: &str) -> Severity {
    if code == "K001" {
        Severity::Error
    } else {
        Severity::Warning
    }
}

/// Add `name` to `names` unless it is there already or blank: a blank
/// name serves no skill.
fn push_once(names: &mut Vec<String>, name: &str) {
    if !name.trim().is_empty() && !names.iter().any(|n| n == name) {
        names.push(name.to_string());
    }
}

/// `path` with its `.` and `..` components resolved by text, never on
/// disk: a `..` takes back the component before it. Following links would
/// turn a macOS temp path into its `/private` twin.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(out.components().next_back(), Some(Component::Normal(_))) || !out.pop()
                {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Why a skill engram with no key findings is not served on `today`.
fn unserved_reason(engram: &SkillEngram, today: Day) -> String {
    let name = engram.name.as_deref().unwrap_or_default();
    if !is_served_status(&engram.status, None, today) {
        return format!(
            "skill `{name}` is not served because its status is `{}`",
            engram.status.trim()
        );
    }
    match engram.valid_to {
        Some(end) => format!(
            "skill `{name}` is not served because its valid_to {} has passed",
            end.ymd()
        ),
        None => format!("skill `{name}` is not served"),
    }
}

/// Whether a walked entry is hidden (its name starts with a dot). The root
/// of a walk is never hidden.
fn hidden(entry: &walkdir::DirEntry) -> bool {
    entry.depth() > 0 && entry.file_name().to_string_lossy().starts_with('.')
}

/// `K008`: a skill engram inside a folder the MANIFEST's Provisioning
/// section declares. The scan leaves those folders out, so they are walked
/// here; a `SKILL.md` is a folder skill, never an engram. Returns the names
/// those engrams carry.
fn check_provisioned_folders(root: &Path, sink: &mut Sink) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for dir in crate::manifest::in_root_artifact_dirs(root) {
        let folder = format!("{}/", slash_rel(root, &dir));
        for entry in WalkDir::new(&dir)
            .into_iter()
            .filter_entry(|e| !hidden(e))
            .filter_map(Result::ok)
        {
            let path = entry.path();
            if !entry.file_type().is_file()
                || path.extension().and_then(|e| e.to_str()) != Some("md")
                || entry.file_name() == SKILL_MD
            {
                continue;
            }
            let Ok(source) = std::fs::read_to_string(path) else {
                continue;
            };
            let rel = slash_rel(root, path);
            let Some(engram) = SkillEngram::from_source(&rel, &source) else {
                continue;
            };
            names.extend(
                engram
                    .name
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty()),
            );
            sink.emit(
                path,
                None,
                "K008",
                Severity::Error,
                format!(
                    "skill engram inside `{folder}`, a folder the MANIFEST's Provisioning section declares: it is not indexed, not searchable and not served; use move_engram to move it to `{DEFAULT_SKILL_ENGRAM_FOLDER}`"
                ),
                Some(format!("move_engram it to `{DEFAULT_SKILL_ENGRAM_FOLDER}`")),
            );
        }
    }
    names
}

/// `K004` and `K005` over every folder under `assets/skills/`: one no skill
/// engram of its name owns, and a skill over the file or byte limit. A
/// folder whose only owner is a skill engram `unindexed` names (one `K008`
/// reports) draws no `K004`. `K005` counts a skill as serving and the
/// engine's upload limit count it ([`over_limit_skills`]): over the files
/// the index holds ([`indexed_asset_path`]), so a hidden file, a disallowed
/// extension or a file over the cap counts in none of them, the folder of
/// its exact spelling, or its only spelling, or every spelling in a clash.
fn check_asset_folders(
    root: &Path,
    owners: &BTreeSet<&str>,
    unindexed: &BTreeSet<String>,
    sink: &mut Sink,
) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut assets: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| is_under_assets(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    assets.sort();
    // The `skills` folder and a skill's folder are matched in any letter
    // case, as `skill_file_of_asset` reads a skill path.
    let owners: BTreeSet<String> = owners
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .chain(unindexed.iter().map(|name| name.to_ascii_lowercase()))
        .collect();
    let skills_dirs: Vec<PathBuf> = assets
        .iter()
        .filter_map(|assets| std::fs::read_dir(assets).ok())
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("skills")
        })
        .map(|e| e.path())
        .collect();
    for skills in &skills_dirs {
        let Ok(entries) = std::fs::read_dir(skills) else {
            continue;
        };
        let mut folders: Vec<_> = entries
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        folders.sort_by_key(|e| e.file_name());
        for folder in folders {
            let name = folder.file_name().to_string_lossy().into_owned();
            let path = folder.path();
            if !owners.contains(&name.to_ascii_lowercase()) {
                sink.emit(
                    &path,
                    None,
                    "K004",
                    Severity::Warning,
                    format!(
                        "skill folder `{name}` belongs to no skill engram: no engram of type skill is named `{name}`"
                    ),
                    Some(format!(
                        "write a skill engram named `{name}` in `{DEFAULT_SKILL_ENGRAM_FOLDER}`, or remove the folder"
                    )),
                );
            }
        }
    }
    let indexed = indexed_skill_files(root, &skills_dirs);
    for (name, folder, reason) in over_limit_skills(&indexed) {
        sink.emit(
            &root.join(folder.trim_end_matches('/')),
            None,
            "K005",
            Severity::Error,
            format!("skill `{name}` {reason}"),
            None,
        );
    }
}

/// Every file below the `skills_dirs` (inside the domain folder `root`)
/// the index holds, as `(the path the index holds it at, bytes)`, without
/// following links.
fn indexed_skill_files(root: &Path, skills_dirs: &[PathBuf]) -> Vec<(String, u64)> {
    skills_dirs
        .iter()
        .flat_map(|dir| {
            WalkDir::new(dir)
                .into_iter()
                .filter_entry(|e| !hidden(e))
                .filter_map(Result::ok)
        })
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            let rel = slash_rel(root, e.path());
            indexed_asset_path(root, &rel, len)
                .ok()
                .map(|indexed| (indexed, len))
        })
        .collect()
}

/// The skills over a limit among the indexed files `files`: `(name,
/// folder, reason)`, by name. Each skill is counted by
/// [`skill_folder_spelling`]'s [`counts`](crate::skill_engram::SkillFolder::counts),
/// the rule serving and the upload limit use, over the same indexed paths,
/// so a spelling of the folder that holds no indexed file cannot steer it.
/// The folder named is the skill's, or the first one of a clash.
fn over_limit_skills(files: &[(String, u64)]) -> Vec<(String, String, String)> {
    let names: BTreeSet<String> = files
        .iter()
        .filter_map(|(rel, _)| skill_file_of_asset(rel).map(|(name, _)| name))
        .collect();
    let mut over = Vec::new();
    for name in names {
        let spelling = skill_folder_spelling(&name, files.iter().map(|(rel, _)| rel.as_str()));
        let (count, bytes) = files
            .iter()
            .filter(|(rel, _)| {
                skill_file_of_asset(rel).is_some_and(|(owner, _)| owner == name)
                    && spelling.counts(rel)
            })
            .fold((0, 0), |(count, bytes), (_, len)| (count + 1, bytes + len));
        let Some(reason) = over_skill_limits(count, bytes) else {
            continue;
        };
        let folder = match &spelling {
            SkillFolder::One(folder) => folder.clone(),
            SkillFolder::Clash(folders) => folders[0].clone(),
            SkillFolder::Empty => continue,
        };
        over.push((name, folder, reason));
    }
    over
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::verify::{Issue, Severity, VerifyOptions, verify_paths};

    const MANIFEST: &str = "---\ntype: manifest\ntitle: MANIFEST\npermalink: manifest\ntags:\n- manifest\nstatus: current\nrecorded_at: 2026-01-01\ntimestamp: 2026-01-01T00:00:00+00:00\n---\n\n## Scope\n\n- Scope text here for the domain\n\n## When to Use\n\n- When testing\n";

    fn write(dir: &Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    /// A MANIFEST with these Provisioning bullets, or none when empty.
    fn manifest(provisioning: &str) -> String {
        if provisioning.is_empty() {
            MANIFEST.to_string()
        } else {
            format!("{MANIFEST}\n## Provisioning\n\n{provisioning}\n")
        }
    }

    /// A skill engram whose frontmatter carries `extra` after the usual keys.
    fn skill(permalink: &str, extra: &str) -> String {
        format!(
            "---\ntype: skill\ntitle: {permalink}\npermalink: {permalink}\ntags:\n- skills\nstatus: current\nrecorded_at: 2026-01-01\n{extra}---\n\n# {permalink}\n\nWhat the skill does.\n"
        )
    }

    /// A complete skill engram named `name`.
    fn good_skill(name: &str) -> String {
        skill(
            name,
            &format!("name: {name}\ndescription: Does {name}.\nversion: 1.0.0\n"),
        )
    }

    fn domain(dir: &Path, name: &str, provisioning: &str) -> std::path::PathBuf {
        let root = dir.join(name);
        write(&root, "MANIFEST.md", &manifest(provisioning));
        root
    }

    fn k_issues(roots: &[&Path]) -> Vec<Issue> {
        verify_paths(roots.iter().copied(), &VerifyOptions::default())
            .unwrap()
            .issues
            .into_iter()
            .filter(|i| i.rule.starts_with('K'))
            .collect()
    }

    #[test]
    fn a_complete_skill_engram_draws_no_finding() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/release.md", &good_skill("release"));
        write(&root, "assets/skills/release/run.sh", "echo hi\n");
        let issues = k_issues(&[&root]);
        assert!(issues.is_empty(), "{issues:#?}");
    }

    #[test]
    fn missing_keys_are_k001_errors_and_malformed_ones_k002_k003_warnings() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/bare.md", &skill("bare", ""));
        write(
            &root,
            "agent-skills/odd.md",
            &skill(
                "odd",
                "name: Odd_Name\ndescription: Does odd.\nversion: v1.0\n",
            ),
        );
        let issues = k_issues(&[&root]);
        let bare: Vec<_> = issues
            .iter()
            .filter(|i| i.path.ends_with("agent-skills/bare.md"))
            .map(|i| i.rule)
            .collect();
        assert_eq!(bare, ["K001", "K001", "K001"], "{issues:#?}");
        let odd: Vec<_> = issues
            .iter()
            .filter(|i| i.path.ends_with("agent-skills/odd.md"))
            .map(|i| i.rule)
            .collect();
        assert_eq!(odd, ["K002", "K003"], "{issues:#?}");
        for issue in &issues {
            let expected = if issue.rule == "K001" {
                Severity::Error
            } else {
                Severity::Warning
            };
            assert_eq!(issue.severity, expected, "{issue:?}");
        }
        assert!(
            issues.iter().all(|i| i.rule != "K009"),
            "an engram with key findings is not also K009: {issues:#?}"
        );
    }

    #[test]
    fn an_asset_folder_without_its_skill_engram_is_k004() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "");
        write(&root, "assets/skills/ghost/a.sh", "echo ghost\n");
        // An engram held back only by its status still owns its folder.
        write(
            &root,
            "agent-skills/old.md",
            &good_skill("old").replace("status: current", "status: retired"),
        );
        write(&root, "assets/skills/old/a.sh", "echo old\n");
        let issues = k_issues(&[&root]);
        let k004: Vec<_> = issues.iter().filter(|i| i.rule == "K004").collect();
        assert_eq!(k004.len(), 1, "{issues:#?}");
        assert!(k004[0].path.ends_with("assets/skills/ghost"), "{issues:#?}");
        assert!(k004[0].message.contains("ghost"), "{issues:#?}");
        assert_eq!(k004[0].severity, Severity::Warning);
    }

    #[test]
    fn a_skill_folder_in_another_letter_case_is_still_its_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/release.md", &good_skill("release"));
        write(&root, "assets/Skills/Release/a.sh", "echo hi\n");
        let issues = k_issues(&[&root]);
        assert!(issues.iter().all(|i| i.rule != "K004"), "{issues:#?}");
    }

    /// K005 counts what the index holds, as the engine's upload limit and
    /// serving do: a hidden file, a disallowed extension and a reserved
    /// skill file name count in none of them.
    #[test]
    fn k005_counts_only_the_files_the_index_holds() {
        assert!(crate::asset_mime("assets/skills/x/a.exe").is_none());
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/many.md", &good_skill("many"));
        for i in 0..512 {
            write(&root, &format!("assets/skills/many/f{i}.txt"), "x");
        }
        for extra in [".hidden.txt", "tool.exe", "SKILL.md", ".git/config.txt"] {
            write(&root, &format!("assets/skills/many/{extra}"), "x");
        }
        let issues = k_issues(&[&root]);
        assert!(issues.iter().all(|i| i.rule != "K005"), "{issues:#?}");
    }

    /// On a disk that tells letter case apart, `foo/` and `Foo/` both read
    /// as the skill `foo`. K005 counts the folder serving reads: the exact
    /// one when there is one, every spelling in a clash.
    #[test]
    fn k005_counts_the_folder_serving_reads() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("probe"), "").unwrap();
        if tmp.path().join("PROBE").exists() {
            // This disk folds case: the two spellings are one folder.
            return;
        }
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/foo.md", &good_skill("foo"));
        write(&root, "agent-skills/bar.md", &good_skill("bar"));
        for i in 0..300 {
            write(&root, &format!("assets/skills/foo/f{i}.txt"), "x");
            write(&root, &format!("assets/skills/Foo/f{i}.txt"), "x");
            write(&root, &format!("assets/skills/Bar/f{i}.txt"), "x");
            write(&root, &format!("assets/skills/BAR/f{i}.txt"), "x");
        }
        let issues = k_issues(&[&root]);
        let k005: Vec<_> = issues.iter().filter(|i| i.rule == "K005").collect();
        assert_eq!(k005.len(), 1, "{issues:#?}");
        assert!(k005[0].message.contains("`bar`"), "{issues:#?}");
        assert!(k005[0].message.contains("600"), "{issues:#?}");
    }

    /// K005 counts by `skill_folder_spelling` over the indexed paths, as
    /// serving does: a skill whose files sit in `Foo/` alone is counted
    /// there, and a clash counts every spelling.
    #[test]
    fn k005_counts_by_the_spelling_of_the_indexed_paths() {
        let mut files = Vec::new();
        for i in 0..300 {
            for folder in ["Foo", "Foo", "Bar", "BAR", "baz", "Baz"] {
                files.push((format!("assets/skills/{folder}/f{i}-{folder}.txt"), 1));
            }
        }
        files.sort();
        files.dedup();
        let over = super::over_limit_skills(&files);
        let named: Vec<(&str, &str)> = over
            .iter()
            .map(|(name, folder, _)| (name.as_str(), folder.as_str()))
            .collect();
        assert_eq!(named, [("bar", "assets/skills/BAR/")], "{over:?}");
        // Foo/ alone holds 300 files; 300 more there pass the 512 limit.
        for i in 300..600 {
            files.push((format!("assets/skills/Foo/g{i}.txt"), 1));
        }
        let over = super::over_limit_skills(&files);
        assert!(
            over.iter().any(|(name, folder, reason)| name == "foo"
                && folder == "assets/skills/Foo/"
                && reason.contains("600")),
            "{over:?}"
        );
    }

    /// K005 works on the paths the index holds: where the disk folds case, a
    /// folder spelled `Assets/` is held as `assets/`, and K005 names it so.
    #[test]
    fn k005_names_the_folder_by_the_path_the_index_holds() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("probe"), "").unwrap();
        if !tmp.path().join("PROBE").exists() {
            // This disk tells case apart: the index skips `Assets/` there.
            return;
        }
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/big.md", &good_skill("big"));
        for i in 0..600 {
            write(&root, &format!("Assets/skills/big/f{i}.txt"), "x");
        }
        let issues = k_issues(&[&root]);
        let k005: Vec<_> = issues.iter().filter(|i| i.rule == "K005").collect();
        assert_eq!(k005.len(), 1, "{issues:#?}");
        let path = k005[0].path.to_string_lossy().replace('\\', "/");
        assert!(path.ends_with("assets/skills/big"), "{path}");
    }

    /// An exact spelling of the folder that holds no indexed file does not
    /// hide the files of the spelling that does: serving reads only the
    /// indexed paths, so K005 does too.
    #[test]
    fn k005_is_not_steered_by_an_empty_exact_spelling() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("probe"), "").unwrap();
        if tmp.path().join("PROBE").exists() {
            // This disk folds case: the two spellings are one folder.
            return;
        }
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/foo.md", &good_skill("foo"));
        write(&root, "assets/skills/foo/.hidden.txt", "x");
        for i in 0..600 {
            write(&root, &format!("assets/skills/Foo/f{i}.txt"), "x");
        }
        let issues = k_issues(&[&root]);
        let k005: Vec<_> = issues.iter().filter(|i| i.rule == "K005").collect();
        assert_eq!(k005.len(), 1, "{issues:#?}");
        assert!(k005[0].message.contains("600"), "{issues:#?}");
    }

    #[test]
    fn a_skill_over_512_files_or_16_mib_is_k005() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/many.md", &good_skill("many"));
        for i in 0..513 {
            write(&root, &format!("assets/skills/many/f{i}.txt"), "x");
        }
        write(&root, "agent-skills/big.md", &good_skill("big"));
        std::fs::create_dir_all(root.join("assets/skills/big")).unwrap();
        for name in ["a.txt", "b.txt"] {
            let file = std::fs::File::create(root.join("assets/skills/big").join(name)).unwrap();
            file.set_len(9 * 1024 * 1024).unwrap();
        }
        // Exactly at the limits: no finding.
        write(&root, "agent-skills/full.md", &good_skill("full"));
        for i in 0..512 {
            write(&root, &format!("assets/skills/full/f{i}.txt"), "x");
        }
        let issues = k_issues(&[&root]);
        let k005: Vec<_> = issues.iter().filter(|i| i.rule == "K005").collect();
        assert_eq!(k005.len(), 2, "{issues:#?}");
        assert!(k005.iter().all(|i| i.severity == Severity::Error));
        assert!(
            k005.iter()
                .any(|i| i.path.ends_with("assets/skills/many") && i.message.contains("513")),
            "{issues:#?}"
        );
        assert!(
            k005.iter().any(|i| i.path.ends_with("assets/skills/big")),
            "{issues:#?}"
        );
    }

    #[test]
    fn two_skill_engrams_or_an_engram_and_a_folder_skill_with_one_name_are_k006() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "- skills: ../tools/skills");
        write(
            &tmp.path().join("tools/skills/x"),
            "SKILL.md",
            "---\nname: x\ndescription: Does x.\n---\n\n# x\n",
        );
        write(&root, "agent-skills/x.md", &good_skill("x"));
        write(&root, "agent-skills/y.md", &good_skill("y"));
        write(
            &root,
            "agent-skills/y-again.md",
            &good_skill("y").replace("permalink: y\n", "permalink: y-again\n"),
        );
        let issues = k_issues(&[&root]);
        let k006: Vec<_> = issues.iter().filter(|i| i.rule == "K006").collect();
        assert_eq!(k006.len(), 2, "{issues:#?}");
        assert!(k006.iter().all(|i| i.severity == Severity::Error));
        let on_y = k006
            .iter()
            .find(|i| i.path.ends_with("agent-skills/y.md"))
            .expect("the second engram named y is the extra holder");
        assert!(on_y.message.contains("agent-skills/y-again.md"), "{on_y:?}");
        let on_x = k006
            .iter()
            .find(|i| i.path.ends_with("tools/skills/x"))
            .expect("the folder skill x is the extra holder");
        assert!(on_x.message.contains("agent-skills/x.md"), "{on_x:?}");
    }

    #[test]
    fn a_skill_name_that_differs_from_another_only_in_letter_case_is_k006() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "");
        write(&root, "agent-skills/foo.md", &good_skill("foo"));
        write(
            &root,
            "agent-skills/upper-foo.md",
            &skill(
                "upper-foo",
                "name: Foo\ndescription: Does Foo.\nversion: 1.0.0\n",
            ),
        );
        let issues = k_issues(&[&root]);
        let k006: Vec<_> = issues.iter().filter(|i| i.rule == "K006").collect();
        assert_eq!(k006.len(), 1, "{issues:#?}");
        assert!(
            k006[0].path.ends_with("agent-skills/upper-foo.md"),
            "{k006:?}"
        );
        assert!(k006[0].message.contains("agent-skills/foo.md"), "{k006:?}");
    }

    #[test]
    fn a_k006_names_a_folder_skill_declared_with_dot_dot_by_its_plain_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "- skills: ../tools/skills");
        write(
            &tmp.path().join("tools/skills/x"),
            "SKILL.md",
            "---\nname: x\ndescription: Does x.\n---\n\n# x\n",
        );
        write(&root, "agent-skills/x.md", &good_skill("x"));
        let issues = k_issues(&[&root]);
        let on_x = issues
            .iter()
            .find(|i| i.rule == "K006" && i.path.ends_with("tools/skills/x"))
            .expect("K006 on the folder skill");
        let plain = crate::verify::forward_slashes(&tmp.path().join("tools/skills/x"));
        assert_eq!(on_x.path, plain, "{on_x:?}");
        assert!(!on_x.path.to_string_lossy().contains(".."), "{on_x:?}");
        let other = issues.iter().filter(|i| i.rule == "K006").count();
        assert_eq!(other, 1, "{issues:#?}");
    }

    #[test]
    fn lexical_resolves_dot_and_dot_dot_by_text() {
        assert_eq!(
            super::lexical(Path::new("/a/eng/../tools/./skills/x")),
            Path::new("/a/tools/skills/x")
        );
        assert_eq!(super::lexical(Path::new("../x")), Path::new("../x"));
        assert_eq!(super::lexical(Path::new("a/../../x")), Path::new("../x"));
    }

    #[test]
    fn push_once_keeps_one_of_each_name_and_no_blank_one() {
        let mut names = Vec::new();
        super::push_once(&mut names, "a");
        super::push_once(&mut names, "a");
        super::push_once(&mut names, "");
        super::push_once(&mut names, "  ");
        assert_eq!(names, ["a"]);
    }

    /// `count` served skill engrams in `root`, named `<prefix>-<i>`.
    fn many_skills(root: &Path, prefix: &str, count: usize) {
        for i in 0..count {
            let name = format!("{prefix}-{i}");
            write(root, &format!("agent-skills/{name}.md"), &good_skill(&name));
        }
    }

    #[test]
    fn more_than_100_served_skills_across_the_checked_domains_is_k007() {
        let built_ins = crate::served_skill::built_in_skills().len();
        assert_eq!(built_ins, 6, "the counts below assume six built-ins");
        let tmp = tempfile::tempdir().unwrap();
        let eng = domain(tmp.path(), "eng", "");
        let ops = domain(tmp.path(), "ops", "");
        many_skills(&eng, "e", 47);
        many_skills(&ops, "o", 47);
        assert!(
            k_issues(&[&eng, &ops]).iter().all(|i| i.rule != "K007"),
            "exactly 100 is within the limit"
        );

        many_skills(&eng, "e", 48);
        many_skills(&ops, "o", 48);
        let issues = k_issues(&[&eng, &ops]);
        let k007: Vec<_> = issues.iter().filter(|i| i.rule == "K007").collect();
        assert_eq!(k007.len(), 1, "{issues:#?}");
        assert_eq!(k007[0].severity, Severity::Warning);
        assert_eq!(k007[0].path, crate::verify::forward_slashes(&eng));
        assert!(k007[0].message.contains("102"), "{:?}", k007[0]);
        assert!(
            k007[0].message.contains("eng") && k007[0].message.contains("ops"),
            "{:?}",
            k007[0]
        );
    }

    #[test]
    fn an_unservable_skill_engram_is_not_counted_toward_k007() {
        let tmp = tempfile::tempdir().unwrap();
        let eng = domain(tmp.path(), "eng", "");
        let ops = domain(tmp.path(), "ops", "");
        many_skills(&eng, "e", 47);
        many_skills(&ops, "o", 47);
        write(
            &eng,
            "agent-skills/noversion.md",
            &skill("noversion", "name: noversion\ndescription: Does it.\n"),
        );
        write(
            &ops,
            "agent-skills/gone.md",
            &good_skill("gone").replace("status: current", "status: retired"),
        );
        let issues = k_issues(&[&eng, &ops]);
        assert!(issues.iter().all(|i| i.rule != "K007"), "{issues:#?}");
    }

    #[test]
    fn a_skill_engram_inside_a_provisioned_folder_is_k008() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "- skills: skills\n- commands: cmds");
        write(&root, "skills/x.md", &good_skill("x"));
        write(&root, "cmds/y.md", &good_skill("y"));
        write(
            &root,
            "skills/z/SKILL.md",
            "---\ntype: skill\nname: z\ndescription: Does z.\n---\n\n# z\n",
        );
        let issues = k_issues(&[&root]);
        let k008: Vec<_> = issues.iter().filter(|i| i.rule == "K008").collect();
        assert_eq!(k008.len(), 2, "{issues:#?}");
        assert!(k008.iter().all(|i| i.severity == Severity::Error));
        let on_x = k008
            .iter()
            .find(|i| i.path.ends_with("skills/x.md"))
            .expect("skills/x.md");
        assert!(on_x.message.contains("`skills/`"), "{on_x:?}");
        assert!(on_x.message.contains("agent-skills/"), "{on_x:?}");
        assert!(on_x.message.contains("move_engram"), "{on_x:?}");
        let on_y = k008
            .iter()
            .find(|i| i.path.ends_with("cmds/y.md"))
            .expect("cmds/y.md");
        assert!(on_y.message.contains("`cmds/`"), "{on_y:?}");
    }

    #[test]
    fn a_folder_owned_only_by_a_k008_engram_draws_no_k004() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "- skills: skills");
        write(&root, "skills/x.md", &good_skill("x"));
        write(&root, "assets/skills/x/run.sh", "echo x\n");
        write(&root, "assets/skills/ghost/run.sh", "echo ghost\n");
        let issues = k_issues(&[&root]);
        assert!(issues.iter().any(|i| i.rule == "K008"), "{issues:#?}");
        let k004: Vec<_> = issues.iter().filter(|i| i.rule == "K004").collect();
        assert_eq!(k004.len(), 1, "{issues:#?}");
        assert!(k004[0].path.ends_with("assets/skills/ghost"), "{issues:#?}");
    }

    #[test]
    fn a_retired_or_expired_skill_engram_is_k009() {
        let tmp = tempfile::tempdir().unwrap();
        let root = domain(tmp.path(), "eng", "");
        write(
            &root,
            "agent-skills/retired.md",
            &good_skill("retired").replace("status: current", "status: retired"),
        );
        write(
            &root,
            "agent-skills/expired.md",
            &skill(
                "expired",
                "name: expired\ndescription: Does it.\nversion: 1.0.0\nvalid_to: 2000-01-01\n",
            ),
        );
        write(&root, "agent-skills/live.md", &good_skill("live"));
        let issues = k_issues(&[&root]);
        let k009: Vec<_> = issues.iter().filter(|i| i.rule == "K009").collect();
        assert_eq!(k009.len(), 2, "{issues:#?}");
        assert!(k009.iter().all(|i| i.severity == Severity::Info));
        assert!(
            k009.iter()
                .any(|i| i.path.ends_with("agent-skills/retired.md")
                    && i.message.contains("retired"))
        );
        assert!(k009.iter().any(
            |i| i.path.ends_with("agent-skills/expired.md") && i.message.contains("2000-01-01")
        ));
    }

    #[test]
    fn one_skill_name_in_two_checked_domains_is_k010() {
        let tmp = tempfile::tempdir().unwrap();
        let eng = domain(tmp.path(), "eng", "");
        let ops = domain(tmp.path(), "ops", "- skills: skills");
        write(&eng, "agent-skills/x.md", &good_skill("x"));
        write(
            &ops,
            "skills/x/SKILL.md",
            "---\nname: x\ndescription: Does x.\n---\n\n# x\n",
        );
        let issues = k_issues(&[&eng, &ops]);
        let k010: Vec<_> = issues.iter().filter(|i| i.rule == "K010").collect();
        assert_eq!(k010.len(), 1, "{issues:#?}");
        assert_eq!(k010[0].severity, Severity::Warning);
        assert_eq!(k010[0].path, crate::verify::forward_slashes(&ops));
        assert!(
            k010[0].message.contains("`eng`")
                && k010[0].message.contains("`x`")
                && k010[0]
                    .message
                    .contains("each copy gets its domain's name in front"),
            "{:?}",
            k010[0]
        );
        assert!(k_issues(&[&eng]).iter().all(|i| i.rule != "K010"));
        assert!(k_issues(&[&ops]).iter().all(|i| i.rule != "K010"));
    }
}

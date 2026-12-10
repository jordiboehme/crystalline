//! How many skills Crystalline serves over MCP, counted the way doctor shows
//! them: the built-ins, then each domain's folder skills (read from disk, as
//! its provisioning decision selects them) and its skill engrams (from a
//! running server's listing). Some harnesses read only the first
//! [`MCP_SKILLS_PER_SERVER`] skills of one server, so doctor warns above it.
//!
//! This is doctor's own count, apart from the `K007` verify rule, which
//! counts the skills of the domains it checks. Both use the same limit.

use std::collections::BTreeMap;

use crate::config::GlobalConfig;
use crate::provision::{EffectiveDecision, EngramSkills};
use crate::served_skill::{
    SkillOrigin, SkillReach, built_in_skills, folder_skill_heads_skipping, skill_reach,
    skills_roots,
};

/// The most skills a harness may read from one MCP server.
pub const MCP_SKILLS_PER_SERVER: usize = 100;

/// The source word for a built-in skill in [`SkillCounts::clashes`].
pub const BUILT_IN_SOURCE: &str = "builtin";

/// The skills served over MCP, by source.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillCounts {
    /// The built-in skills.
    pub built_in: usize,
    /// Each domain that serves at least one skill and how many, in config
    /// order; domains only the listing names come last.
    pub domains: Vec<(String, usize)>,
    /// No server listing came, so skill engrams are not counted.
    pub engrams_unknown: bool,
    /// Every skill name served by more than one source, sorted by name, with
    /// its sources: [`BUILT_IN_SOURCE`] first, then domains in config order.
    /// A skill engram that shares a name with a folder skill of its own
    /// domain wins that name and is no clash.
    pub clashes: Vec<(String, Vec<String>)>,
    /// Domains with folder skills that could not be read and were not
    /// counted (a `SKILL.md` or a skills root that cannot be read), in config
    /// order. Serving skips those skills too.
    pub unreadable: Vec<String>,
}

impl SkillCounts {
    /// Every skill counted.
    pub fn total(&self) -> usize {
        self.built_in + self.domains.iter().map(|(_, n)| n).sum::<usize>()
    }

    /// Whether the total is above [`MCP_SKILLS_PER_SERVER`].
    pub fn over_limit(&self) -> bool {
        self.total() > MCP_SKILLS_PER_SERVER
    }

    /// The domains with the most skills, most first, at most `n`; a tie goes
    /// by name.
    pub fn biggest(&self, n: usize) -> Vec<(String, usize)> {
        let mut ranked = self.domains.clone();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        ranked.truncate(n);
        ranked
    }
}

/// Count the skills served over MCP to this machine's owner.
///
/// Built-ins are the served built-ins. A file domain counts its folder
/// skills that the decision it runs on selects (the one in `global`, or the
/// default its MANIFEST sets; undecided or denied serves none); a skill whose `SKILL.md` cannot be read is skipped, as serving
/// skips it, and its domain is named in `unreadable`.
/// Each domain then adds its skill engrams from a [`EngramSkills::Known`]
/// listing, which a server already filtered by the same decision, file and
/// virtual domains alike. With [`EngramSkills::Unknown`] only folder skills
/// are counted and `engrams_unknown` is set.
pub fn served_skill_counts(global: &GlobalConfig, engram_skills: &EngramSkills) -> SkillCounts {
    let built_ins: Vec<String> = built_in_skills().into_iter().map(|s| s.name).collect();
    // Domain name to the names it serves, in config order.
    let mut served: Vec<(String, Vec<String>)> = Vec::new();
    let mut unreadable = Vec::new();
    for (domain, entry) in &global.domains {
        let mut names = Vec::new();
        // Read only what serving reads: nothing for a decision that serves
        // no skill, only the named folders for a pick.
        let effective = EffectiveDecision::of_machine(entry);
        let only = match skill_reach(effective.decision()) {
            SkillReach::Nothing => None,
            SkillReach::Names(names) => Some(Some(names)),
            SkillReach::Everything => Some(None),
        };
        if let (Some(only), Some(decision)) = (only, effective.decision())
            && !entry.is_virtual()
        {
            let (heads, skipped) =
                folder_skill_heads_skipping(domain, &skills_roots(domain, entry), only.as_deref());
            if !skipped.is_empty() {
                unreadable.push(domain.clone());
            }
            names.extend(
                heads
                    .into_iter()
                    .filter(|h| decision.selects(&h.provision_key(), h.optional))
                    .map(|h| h.name),
            );
        }
        served.push((domain.clone(), names));
    }
    if let EngramSkills::Known(listing) = engram_skills {
        for skill in listing {
            let SkillOrigin::Engram { domain, .. } = &skill.origin else {
                continue;
            };
            let at = match served.iter().position(|(d, _)| d == domain) {
                Some(at) => at,
                None => {
                    served.push((domain.clone(), Vec::new()));
                    served.len() - 1
                }
            };
            let names = &mut served[at].1;
            // An engram wins a name it shares with a folder skill of its
            // own domain: one skill, not two.
            if !names.contains(&skill.name) {
                names.push(skill.name.clone());
            }
        }
    }

    let mut sources: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for name in &built_ins {
        sources
            .entry(name)
            .or_default()
            .push(BUILT_IN_SOURCE.to_string());
    }
    for (domain, names) in &served {
        for name in names {
            let list = sources.entry(name).or_default();
            if !list.contains(domain) {
                list.push(domain.clone());
            }
        }
    }
    let clashes = sources
        .into_iter()
        .filter(|(_, from)| from.len() > 1)
        .map(|(name, from)| (name.to_string(), from))
        .collect();

    SkillCounts {
        built_in: built_ins.len(),
        domains: served
            .into_iter()
            .filter(|(_, names)| !names.is_empty())
            .map(|(domain, names)| (domain, names.len()))
            .collect(),
        engrams_unknown: matches!(engram_skills, EngramSkills::Unknown),
        clashes,
        unreadable,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::served_skill::{ServedSkill, SkillFile};

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A file domain at `dir` whose MANIFEST declares a `skills` folder,
    /// with one folder skill per name.
    fn file_domain(dir: &Path, name: &str, skills: &[&str]) {
        write(
            &dir.join("MANIFEST.md"),
            &format!(
                "---\ntype: manifest\ntitle: {name}\npermalink: manifest\n---\n\n# {name}\n\n\
                 ## Scope\n\n- {name}\n\n## When to Use\n\n- {name}\n\n\
                 ## Provisioning\n\n- skills: skills\n"
            ),
        );
        for skill in skills {
            write(
                &dir.join("skills").join(skill).join("SKILL.md"),
                &format!("---\nname: {skill}\ndescription: Does {skill}.\n---\n\nBody.\n"),
            );
        }
    }

    fn engram_skill(domain: &str, name: &str) -> ServedSkill {
        ServedSkill {
            prefix: format!("domain/{domain}"),
            name: name.to_string(),
            description: format!("Does {name}."),
            origin: SkillOrigin::Engram {
                domain: domain.to_string(),
                permalink: format!("skills/{name}"),
                version: "1.0.0".to_string(),
            },
            files: vec![SkillFile {
                path: "SKILL.md".to_string(),
                bytes: Vec::new(),
                sha256: Some("sha256:00".to_string()),
            }],
        }
    }

    fn config(yaml: &str) -> GlobalConfig {
        serde_yaml_ng::from_str(yaml).unwrap()
    }

    #[test]
    fn a_domain_on_its_default_counts_as_an_allowed_one() {
        let tmp = tempfile::tempdir().unwrap();
        let one = tmp.path().join("one");
        file_domain(&one, "one", &["a", "b"]);
        let global = config(&format!("domains:\n  one:\n    path: {}\n", one.display()));
        let counted = || served_skill_counts(&global, &EngramSkills::Unknown).domains;
        assert_eq!(counted(), vec![]);
        let manifest = one.join("MANIFEST.md");
        let text = std::fs::read_to_string(&manifest).unwrap();
        let text = text.replace("title: one", "title: one\nprovisioning: allow");
        std::fs::write(&manifest, text).unwrap();
        assert_eq!(counted(), vec![("one".to_string(), 2)]);
    }

    #[test]
    fn the_count_adds_built_ins_folder_skills_and_skill_engrams() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        file_domain(&one, "one", &["a", "b"]);
        file_domain(&two, "two", &[]);
        let global = config(&format!(
            "domains:\n  one:\n    path: {}\n    provision: true\n  two:\n    path: {}\n    provision: true\n  v:\n    kind: virtual\n",
            one.display(),
            two.display()
        ));
        let built_in = built_in_skills().len();

        let known = EngramSkills::Known(vec![engram_skill("two", "x"), engram_skill("v", "y")]);
        let counts = served_skill_counts(&global, &known);
        assert_eq!(counts.built_in, built_in);
        assert_eq!(
            counts.domains,
            vec![
                ("one".to_string(), 2),
                ("two".to_string(), 1),
                ("v".to_string(), 1)
            ]
        );
        assert!(!counts.engrams_unknown);
        assert_eq!(counts.total(), built_in + 4);
        assert!(counts.clashes.is_empty(), "{:?}", counts.clashes);

        let counts = served_skill_counts(&global, &EngramSkills::Unknown);
        assert_eq!(counts.domains, vec![("one".to_string(), 2)]);
        assert!(counts.engrams_unknown);
    }

    #[test]
    fn a_domain_without_a_decision_serves_no_folder_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        file_domain(&one, "one", &["a", "b"]);
        file_domain(&two, "two", &["c", "d"]);
        let global = config(&format!(
            "domains:\n  one:\n    path: {}\n  two:\n    path: {}\n    provision:\n      only: [skills/c]\n",
            one.display(),
            two.display()
        ));
        let counts = served_skill_counts(&global, &EngramSkills::Unknown);
        assert_eq!(counts.domains, vec![("two".to_string(), 1)]);
    }

    #[test]
    fn clashing_names_are_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        file_domain(&one, "one", &["deploy", "own"]);
        file_domain(&two, "two", &["deploy", "crystalline-routing"]);
        let global = config(&format!(
            "domains:\n  one:\n    path: {}\n    provision: true\n  two:\n    path: {}\n    provision: true\n",
            one.display(),
            two.display()
        ));
        // A skill engram of `one` named like its own folder skill wins it:
        // no clash, and one skill.
        let known = EngramSkills::Known(vec![engram_skill("one", "own")]);
        let counts = served_skill_counts(&global, &known);
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            counts.clashes,
            vec![
                (
                    "crystalline-routing".to_string(),
                    strings(&["builtin", "two"])
                ),
                ("deploy".to_string(), strings(&["one", "two"])),
            ]
        );
        assert_eq!(
            counts.domains,
            vec![("one".to_string(), 2), ("two".to_string(), 2)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_skill_is_skipped_and_its_domain_named() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let one = tmp.path().join("one");
        file_domain(&one, "one", &["a", "b"]);
        let locked = one.join("skills/b/SKILL.md");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Running as root reads it anyway: nothing to check then.
        if std::fs::read(&locked).is_ok() {
            return;
        }
        let global = config(&format!(
            "domains:\n  one:\n    path: {}\n    provision: true\n",
            one.display()
        ));
        let counts = served_skill_counts(&global, &EngramSkills::Unknown);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(counts.domains, vec![("one".to_string(), 1)]);
        assert_eq!(counts.unreadable, vec!["one".to_string()]);
    }

    /// A domain whose decision serves no skill is not read, so an
    /// unreadable skill there names nothing.
    #[cfg(unix)]
    #[test]
    fn a_domain_that_serves_no_skill_is_not_read() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        file_domain(&one, "one", &["a"]);
        file_domain(&two, "two", &["b"]);
        let locked = [one.join("skills/a/SKILL.md"), two.join("skills/b/SKILL.md")];
        for path in &locked {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        if std::fs::read(&locked[0]).is_ok() {
            return; // root reads it anyway
        }
        let global = config(&format!(
            "domains:\n  one:\n    path: {}\n    provision: false\n  two:\n    path: {}\n    provision:\n      only: [commands/x]\n",
            one.display(),
            two.display()
        ));
        let counts = served_skill_counts(&global, &EngramSkills::Unknown);
        for path in &locked {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert!(counts.unreadable.is_empty(), "{:?}", counts.unreadable);
        assert!(counts.domains.is_empty());
    }

    /// A pick reads only the skill folders it names, as serving does, so an
    /// unreadable skill it does not name names nothing.
    #[cfg(unix)]
    #[test]
    fn a_pick_reads_only_the_skills_it_names() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let one = tmp.path().join("one");
        file_domain(&one, "one", &["a", "b"]);
        let locked = one.join("skills/b/SKILL.md");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&locked).is_ok() {
            return; // root reads it anyway
        }
        let global = config(&format!(
            "domains:\n  one:\n    path: {}\n    provision:\n      only: [skills/a, skills/Not_Valid]\n",
            one.display()
        ));
        let counts = served_skill_counts(&global, &EngramSkills::Unknown);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(counts.unreadable.is_empty(), "{:?}", counts.unreadable);
        assert_eq!(counts.domains, vec![("one".to_string(), 1)]);
    }

    #[test]
    fn the_biggest_domains_come_first() {
        let counts = SkillCounts {
            built_in: 6,
            domains: vec![
                ("a".to_string(), 3),
                ("b".to_string(), 70),
                ("c".to_string(), 40),
            ],
            ..SkillCounts::default()
        };
        assert_eq!(counts.total(), 119);
        assert!(counts.over_limit());
        assert_eq!(
            counts.biggest(2),
            vec![("b".to_string(), 70), ("c".to_string(), 40)]
        );
    }
}

//! Two domains that ship a skill of the same name, copied as files: every
//! domain of the clash gets a folder of its own, `<domain name>-<skill>`.
//!
//! [`World`] holds a machine with one files harness (Codex, so
//! `~/.agents/skills`), folder skills on disk and skill engrams a pretend
//! daemon serves. [`World::start`] and [`World::apply`] make the same two
//! round trips a session start and an explicit apply make.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use super::*;
use crystalline_core::config::Provision;
use crystalline_core::provision::EngramSkills;

type Files = Vec<(String, String)>;

/// Holds the lock on `HOME`: drop one before the next is made.
struct World {
    home: tempfile::TempDir,
    previous: Vec<(&'static str, Option<OsString>)>,
    dirs: BTreeMap<String, tempfile::TempDir>,
    global: GlobalConfig,
    /// Skill engrams the daemon serves: domain, name, files.
    engrams: Vec<(String, String, Files)>,
    harnesses: Vec<HarnessKind>,
    over_mcp: Vec<HarnessKind>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// What a session start or an apply did.
#[derive(Debug)]
struct Run {
    fetched: Vec<(String, String)>,
    notices: Vec<String>,
}

impl Drop for World {
    fn drop(&mut self) {
        for (key, value) in self.previous.drain(..) {
            // SAFETY: still under HOME_LOCK (the guard field drops after this).
            unsafe {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

/// The `SKILL.md` of the skill `name` of `domain`.
fn skill_md(domain: &str, name: &str) -> String {
    format!("---\nname: {name}\ndescription: A skill.\n---\n\nfrom {domain}/{name}\n")
}

/// A skill of `domain`: its `SKILL.md` and the files `more`, each saying
/// where it comes from.
fn skill(domain: &str, name: &str, more: &[&str]) -> Files {
    let mut files = vec![("SKILL.md".to_string(), skill_md(domain, name))];
    for path in more {
        files.push((path.to_string(), format!("from {domain}/{name}\n")));
    }
    files
}

impl World {
    fn new() -> World {
        let guard = HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let home = tempfile::tempdir().unwrap();
        let previous = ["HOME", "COPILOT_HOME", "XDG_CONFIG_HOME"]
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect();
        // SAFETY: guarded by HOME_LOCK; restored in Drop.
        unsafe {
            std::env::set_var("HOME", home.path());
            std::env::remove_var("COPILOT_HOME");
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        World {
            home,
            previous,
            dirs: BTreeMap::new(),
            global: GlobalConfig::default(),
            engrams: Vec::new(),
            harnesses: vec![Codex],
            over_mcp: Vec::new(),
            _guard: guard,
        }
    }

    /// Register `domain` with a skills folder, allowed.
    fn domain(&mut self, domain: &str) -> &mut World {
        let dir = tempfile::tempdir().unwrap();
        let mut entry = DomainEntry::file(dir.path());
        entry.provision = Some(Provision::all());
        self.dirs.insert(domain.to_string(), dir);
        self.global.domains.insert(domain.to_string(), entry);
        self.declare(domain, None);
        self
    }

    /// Register a virtual `domain`, allowed.
    fn virtual_domain(&mut self, domain: &str) -> &mut World {
        let mut entry = DomainEntry::virtual_domain();
        entry.provision = Some(Provision::all());
        self.global.domains.insert(domain.to_string(), entry);
        self
    }

    /// Write `domain`'s MANIFEST with `domain_name: <name>` or without one.
    fn declare(&mut self, domain: &str, name: Option<&str>) -> &mut World {
        let line = name.map_or(String::new(), |n| format!("domain_name: {n}\n"));
        std::fs::write(
            self.dirs[domain].path().join("MANIFEST.md"),
            format!(
                "---\ntype: manifest\ntitle: {domain}\npermalink: manifest\n{line}---\n\n# {domain}\n\n## Provisioning\n\n- skills: skills\n"
            ),
        )
        .unwrap();
        self
    }

    /// Give `domain` a folder skill.
    fn folder(&mut self, domain: &str, name: &str, more: &[&str]) -> &mut World {
        for (path, body) in skill(domain, name, more) {
            write(
                self.dirs[domain].path(),
                &format!("skills/{name}/{path}"),
                &body,
            );
        }
        self
    }

    fn drop_folder(&mut self, domain: &str, name: &str) {
        std::fs::remove_dir_all(self.dirs[domain].path().join("skills").join(name)).unwrap();
    }

    /// Give `domain` a skill engram.
    fn engram(&mut self, domain: &str, name: &str, more: &[&str]) -> &mut World {
        self.engrams.push((
            domain.to_string(),
            name.to_string(),
            skill(domain, name, more),
        ));
        self
    }

    fn decide(&mut self, domain: &str, decision: Provision) {
        self.global.domains.get_mut(domain).unwrap().provision = Some(decision);
    }

    fn receipt(&self) -> PathBuf {
        self.home.path().join("state/provisions.json")
    }

    fn rows(&self) -> BTreeMap<String, provision::InstalledFile> {
        provision::load(&self.receipt()).unwrap().harnesses["codex"]
            .files
            .clone()
    }

    /// The daemon's listing: what the decisions serve, with the bytes of the
    /// skills `bytes` names.
    fn listing(&self, bytes: &[(String, String)]) -> Vec<ServedSkill> {
        self.engrams
            .iter()
            .filter(|(domain, name, _)| {
                self.global
                    .domains
                    .get(domain)
                    .and_then(|e| e.provision.as_ref())
                    .is_some_and(|p| p.selects(&format!("skills/{name}"), false))
            })
            .map(|(domain, name, files)| {
                let with_bytes = bytes.contains(&(domain.clone(), name.clone()));
                ServedSkill {
                    prefix: skill_prefix_for_domain(domain),
                    name: name.clone(),
                    description: "A skill.".to_string(),
                    origin: SkillOrigin::Engram {
                        domain: domain.clone(),
                        permalink: name.clone(),
                        version: "1".to_string(),
                    },
                    files: files
                        .iter()
                        .map(|(path, body)| SkillFile {
                            path: path.clone(),
                            bytes: if with_bytes {
                                body.as_bytes().to_vec()
                            } else {
                                Vec::new()
                            },
                            sha256: Some(format!("sha256:{}", hex(body.as_bytes()))),
                        })
                        .collect(),
                }
            })
            .collect()
    }

    fn fetch(&self, explicit: bool) -> Vec<(String, String)> {
        provision::engram_skills_to_fetch(
            &self.global,
            &self.receipt(),
            &self.harnesses,
            &self.over_mcp,
            &self.listing(&[]),
            explicit,
        )
    }

    fn session(&self, engrams: &EngramSkills) -> Vec<String> {
        provision::session_notices(
            &self.global,
            &self.receipt(),
            &self.harnesses,
            &self.over_mcp,
            engrams,
            &no_env(),
        )
    }

    /// A session start with a daemon.
    fn start(&self) -> Run {
        let fetched = self.fetch(false);
        let notices = self.session(&known(self.listing(&fetched)));
        Run { fetched, notices }
    }

    /// A session start whose second round trip, the one for the bytes, fails.
    fn start_without_bytes(&self) -> Vec<String> {
        self.session(&known(self.listing(&[])))
    }

    /// A session start without a daemon.
    fn start_offline(&self) -> Vec<String> {
        self.session(&EngramSkills::Unknown)
    }

    /// An explicit apply with a daemon.
    fn apply(&self) -> Run {
        let fetched = self.fetch(true);
        let notices = self.apply_engrams(&known(self.listing(&fetched))).notices;
        Run { fetched, notices }
    }

    fn apply_engrams(&self, engrams: &EngramSkills) -> provision::ApplyReport {
        apply_with(
            &self.global,
            &self.receipt(),
            &self.harnesses,
            &self.over_mcp,
            engrams,
        )
    }

    fn status(&self, engrams: &EngramSkills) -> provision::HarnessStatus {
        provision::status(
            &self.global,
            &self.receipt(),
            &self.harnesses,
            &self.over_mcp,
            engrams,
            &no_env(),
        )
        .unwrap()
        .harnesses
        .remove(0)
    }

    fn skills_folder(&self) -> PathBuf {
        self.home.path().join(".agents/skills")
    }

    /// Every file under the harness's skills folder with its text.
    fn copies(&self) -> BTreeMap<String, String> {
        copies_in(&self.skills_folder())
    }

    /// The skill folders on disk.
    fn folders(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .copies()
            .keys()
            .map(|k| k.split('/').next().unwrap().to_string())
            .collect();
        out.dedup();
        out
    }

    /// No skill folder holds files of two skills, letter case aside.
    fn assert_never_mixed(&self, when: &str) {
        let mut owner: BTreeMap<String, String> = BTreeMap::new();
        for (path, text) in self.copies() {
            // A person's edit an apply put aside; nothing loads it.
            if path.ends_with(".bak") {
                continue;
            }
            let folder = path.split('/').next().unwrap().to_lowercase();
            let from = text
                .lines()
                .rev()
                .find(|l| l.starts_with("from "))
                .unwrap_or_else(|| panic!("{when}: {path} says no origin"))
                .to_string();
            let first = owner.entry(folder).or_insert_with(|| from.clone());
            assert_eq!(*first, from, "{when}: {path}\n{:#?}", self.copies());
        }
    }

    /// Every selected skill is copied once or recorded as left out, and one
    /// that only one domain ships has its plain name.
    fn assert_complete(&self, when: &str) {
        let mut selected: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for (domain, entry) in &self.global.domains {
            if entry.provision != Some(Provision::all()) {
                continue;
            }
            let mut own: BTreeMap<String, String> = BTreeMap::new();
            for path in copies_in(&self.dirs[domain].path().join("skills")).keys() {
                let name = path.split('/').next().unwrap();
                own.insert(name.to_lowercase(), name.to_string());
            }
            for (_, name, _) in self.engrams.iter().filter(|(d, _, _)| d == domain) {
                own.insert(name.to_lowercase(), name.clone());
            }
            for (folded, name) in own {
                selected
                    .entry(folded)
                    .or_default()
                    .push((domain.clone(), name));
            }
        }
        // A `.bak` left behind can keep a folder's old letter case alive.
        let copies: BTreeMap<String, String> = self
            .copies()
            .into_iter()
            .map(|(path, text)| {
                let (folder, rest) = path.split_once('/').unwrap();
                (format!("{}/{rest}", folder.to_lowercase()), text)
            })
            .collect();
        let names = provision::load(&self.receipt()).unwrap().skill_names;
        let mut expected = 0;
        for group in selected.values() {
            for (domain, name) in group {
                let recorded = names.get(domain).and_then(|n| n.get(name));
                if group.len() == 1 {
                    assert_eq!(recorded, None, "{when}: {domain}/{name}");
                }
                let folder = match recorded {
                    Some(None) => continue,
                    Some(Some(copy)) => copy,
                    None => name,
                };
                expected += 1;
                let md = copies.get(&format!("{}/SKILL.md", folder.to_lowercase()));
                assert!(
                    md.is_some_and(|md| {
                        md.contains(&format!("name: {folder}\n"))
                            && md.contains(&format!("from {domain}/{name}\n"))
                    }),
                    "{when}: {domain}/{name} as {folder}: {copies:#?}"
                );
            }
        }
        let copied = copies.keys().filter(|k| k.ends_with("/SKILL.md")).count();
        assert_eq!(copied, expected, "{when}: {copies:#?}");
    }

    /// What tells a run that wrote from one that did not: the receipt's and
    /// each copy's inode and times (every write here makes a new file).
    fn fingerprint(&self) -> Vec<(String, u64, i64, i64)> {
        let mut paths = vec![self.receipt()];
        paths.extend(self.copies().keys().map(|k| self.skills_folder().join(k)));
        paths
            .into_iter()
            .map(|p| {
                let m = std::fs::metadata(&p).unwrap();
                (p.display().to_string(), m.ino(), m.mtime(), m.mtime_nsec())
            })
            .collect()
    }

    /// A start changes nothing and asks for nothing.
    fn assert_settled(&self, when: &str) {
        let before = self.fingerprint();
        let run = self.start();
        assert!(run.fetched.is_empty(), "{when}: {run:?}");
        assert!(run.notices.is_empty(), "{when}: {run:?}");
        assert_eq!(self.fingerprint(), before, "{when}: nothing written");
    }

    /// Put the machine in the state 0.38.1 left it in: the clash settled
    /// file by file, the first domain first, and a receipt in its shape.
    fn install_as_0_38_1(&self) {
        let mut files = serde_json::Map::new();
        let mut sources = serde_json::Map::new();
        let mut digests = serde_json::Map::new();
        let mut copy_keys = serde_json::Map::new();
        for domain in self.global.domains.keys() {
            let mut shipped: Files = Vec::new();
            if let Some(dir) = self.dirs.get(domain) {
                let mut stamps = serde_json::Map::new();
                for (rel, body) in copies_in(&dir.path().join("skills")) {
                    let meta = std::fs::metadata(dir.path().join("skills").join(&rel)).unwrap();
                    stamps.insert(
                        format!("skills/{rel}"),
                        serde_json::json!({"mtime": meta.mtime(), "size": meta.len(), "sha256": hex(body.as_bytes())}),
                    );
                    shipped.push((rel, body));
                }
                sources.insert(domain.clone(), serde_json::json!({ "files": stamps }));
            }
            let mut own = serde_json::Map::new();
            for (_, name, skill) in self.engrams.iter().filter(|(d, _, _)| d == domain) {
                for (path, body) in skill {
                    own.insert(
                        format!("skills/{name}/{path}"),
                        serde_json::json!(hex(body.as_bytes())),
                    );
                    shipped.push((format!("{name}/{path}"), body.clone()));
                }
            }
            if !own.is_empty() {
                let keys: Vec<&String> = own.keys().collect();
                copy_keys.insert(domain.clone(), serde_json::json!(keys));
                digests.insert(domain.clone(), serde_json::Value::Object(own));
            }
            for (rel, body) in shipped {
                let key = format!("skills/{rel}");
                if files.contains_key(&key) {
                    continue;
                }
                write(&self.skills_folder(), &rel, &body);
                files.insert(
                    key,
                    serde_json::json!({"domain": domain, "sha256": hex(body.as_bytes())}),
                );
            }
        }
        let mut receipt = serde_json::json!({
            "format": 1,
            "sources": sources,
            "harnesses": {"codex": {"files": files, "mcps": {}}},
        });
        if !digests.is_empty() {
            receipt["engram_skills"] = digests.into();
            receipt["engram_copies"] = copy_keys.into();
        }
        std::fs::create_dir_all(self.receipt().parent().unwrap()).unwrap();
        std::fs::write(self.receipt(), receipt.to_string()).unwrap();
    }
}

fn copies_in(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().display().to_string(),
                    std::fs::read_to_string(&path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// The copies of `skill(domain, name, more)` under the folder `as_name`,
/// whose `SKILL.md` carries that name.
fn copied_as(domain: &str, name: &str, more: &[&str], as_name: &str) -> BTreeMap<String, String> {
    skill(domain, name, more)
        .into_iter()
        .map(|(path, body)| {
            (
                format!("{as_name}/{path}"),
                body.replace(&format!("name: {name}\n"), &format!("name: {as_name}\n")),
            )
        })
        .collect()
}

fn all(of: &[BTreeMap<String, String>]) -> BTreeMap<String, String> {
    of.iter()
        .flatten()
        .map(|(path, text)| (path.clone(), text.clone()))
        .collect()
}

const RUN: &str = "scripts/run.sh";
const X: &str = "release-checks";

/// `eng` and `ops` both ship `release-checks`, only `ops` with a script.
fn two_folders() -> World {
    let mut w = World::new();
    w.domain("eng").domain("ops");
    w.folder("eng", X, &[]).folder("ops", X, &[RUN]);
    w
}

/// The same two as skill engrams, `eng`'s in a virtual domain.
fn two_engrams() -> World {
    let mut w = World::new();
    w.virtual_domain("eng").domain("ops");
    w.engram("eng", X, &[]).engram("ops", X, &[RUN]);
    w
}

/// `eng` ships a folder skill, `ops` a skill engram.
fn one_of_each() -> World {
    let mut w = World::new();
    w.domain("eng").domain("ops");
    w.folder("eng", X, &[]).engram("ops", X, &[RUN]);
    w
}

fn both_prefixed() -> BTreeMap<String, String> {
    all(&[
        copied_as("eng", X, &[], "eng-release-checks"),
        copied_as("ops", X, &[RUN], "ops-release-checks"),
    ])
}

type Scenario = (&'static str, fn() -> World);

const CLASHES: [Scenario; 3] = [
    ("folders", two_folders),
    ("engrams", two_engrams),
    ("one of each", one_of_each),
];

// --- the rules -------------------------------------------------------------------

#[test]
fn each_domain_of_a_clash_gets_a_clean_folder_of_its_own() {
    for (kind, scenario) in CLASHES {
        let w = scenario();
        let run = w.apply();
        assert_eq!(w.copies(), both_prefixed(), "{kind}");
        let about: Vec<&String> = run.notices.iter().filter(|n| n.contains(X)).collect();
        assert_eq!(about.len(), 1, "{kind}: one notice per clash: {about:?}");
        for part in [
            "`eng`",
            "`ops`",
            "`release-checks`",
            "`eng-release-checks`",
            "`ops-release-checks`",
        ] {
            assert!(about[0].contains(part), "{kind}: {part} in {}", about[0]);
        }
    }
}

#[test]
fn three_domains_each_get_their_own_folder() {
    let mut w = two_folders();
    w.virtual_domain("qa").engram("qa", X, &["notes.txt"]);
    w.apply();
    let mut want = both_prefixed();
    want.extend(copied_as("qa", X, &["notes.txt"], "qa-release-checks"));
    assert_eq!(w.copies(), want);
}

#[test]
fn every_harness_gets_the_same_names() {
    for harness in HarnessKind::ALL {
        let mut w = two_folders();
        w.harnesses = vec![harness];
        w.apply();
        let folder = crystalline_core::harness::artifact_base(
            harness,
            crystalline_core::ArtifactType::Skills,
        )
        .unwrap()
        .unwrap();
        assert_eq!(copies_in(&folder), both_prefixed(), "{harness:?}");
    }
}

#[test]
fn without_a_clash_nothing_is_renamed_and_the_receipt_says_nothing_new() {
    let mut w = two_folders();
    w.drop_folder("ops", X);
    w.folder("ops", "deploy", &[RUN]);
    w.apply();
    assert_eq!(
        w.copies(),
        all(&[
            copied_as("eng", X, &[], X),
            copied_as("ops", "deploy", &[RUN], "deploy"),
        ])
    );
    let text = std::fs::read_to_string(w.receipt()).unwrap();
    assert!(!text.contains("skill_names"), "{text}");
    assert!(!text.contains("\"source\""), "{text}");
}

#[test]
fn a_skill_the_decision_leaves_out_clashes_with_nothing() {
    for decision in [
        Provision::Deny,
        Provision::Only(vec!["skills/other".into()]),
    ] {
        let mut w = two_folders();
        w.decide("ops", decision);
        w.apply();
        assert_eq!(w.copies(), copied_as("eng", X, &[], X));
    }
    let mut w = two_folders();
    w.global.domains.get_mut("ops").unwrap().provision = None;
    w.apply();
    assert_eq!(w.copies(), copied_as("eng", X, &[], X), "undecided");
}

/// An optional skill nobody took is not selected, so it clashes with
/// nothing, at a session start and for the fetch question too.
#[test]
fn an_optional_skill_nobody_took_clashes_with_nothing() {
    let mut w = World::new();
    w.domain("eng").domain("ops");
    w.engram("eng", X, &[]).folder("ops", X, &[]);
    write(
        w.dirs["ops"].path(),
        "skills/release-checks/SKILL.md",
        "---\nname: release-checks\nmetadata:\n  provision: optional\n---\n\nfrom ops\n",
    );
    w.apply();
    assert_eq!(w.copies(), copied_as("eng", X, &[], X));
    w.assert_settled("the optional one stays out");
}

#[test]
fn names_that_differ_in_letter_case_only_clash() {
    let mut w = World::new();
    w.domain("eng").domain("ops");
    w.folder("eng", "Release-Checks", &[])
        .folder("ops", X, &[RUN]);
    w.apply();
    assert_eq!(
        w.copies(),
        all(&[
            copied_as("eng", "Release-Checks", &[], "eng-Release-Checks"),
            copied_as("ops", X, &[RUN], "ops-release-checks"),
        ])
    );
    w.assert_settled("letter case");
}

#[test]
fn the_prefix_is_the_declared_domain_name_as_a_skill_name_part() {
    let mut w = two_folders();
    w.declare("eng", Some("Team.Design"));
    w.apply();
    assert_eq!(
        w.folders(),
        ["ops-release-checks", "team-design-release-checks"]
    );
}

/// `eng` declares the name `ops` is registered under (shadowed), and two
/// others declare one name (contested): each falls back to its local name.
#[test]
fn a_shadowed_or_contested_domain_name_gives_the_local_name() {
    let mut w = two_folders();
    w.declare("eng", Some("ops"));
    w.domain("a").domain("b");
    w.folder("a", X, &[]).folder("b", X, &[]);
    w.declare("a", Some("shared")).declare("b", Some("shared"));
    w.apply();
    assert_eq!(
        w.folders(),
        [
            "a-release-checks",
            "b-release-checks",
            "eng-release-checks",
            "ops-release-checks"
        ]
    );
}

#[test]
fn a_name_that_already_carries_the_prefix_is_not_prefixed_twice() {
    let mut w = World::new();
    w.domain("eng").domain("ops");
    w.folder("eng", "eng-checks", &[])
        .folder("ops", "eng-checks", &[RUN]);
    w.apply();
    assert_eq!(
        w.copies(),
        all(&[
            copied_as("eng", "eng-checks", &[], "eng-checks"),
            copied_as("ops", "eng-checks", &[RUN], "ops-eng-checks"),
        ])
    );
    w.assert_settled("a prefix that was there");
}

/// Each reason a prefixed name cannot be used leaves that one skill out,
/// with one notice naming the domain and the skill.
#[test]
fn a_prefixed_name_that_cannot_be_used_leaves_that_skill_out() {
    let check = |w: &World, domain: &str, name: &str, why: &str, want: &[&str]| {
        let run = w.apply();
        assert_eq!(w.folders(), want, "{why}");
        w.assert_never_mixed(why);
        let left_out: Vec<&String> = run
            .notices
            .iter()
            .filter(|n| n.contains("not copied"))
            .collect();
        assert_eq!(left_out.len(), 1, "{why}: {:?}", run.notices);
        assert!(
            left_out[0].contains(&format!("`{domain}`"))
                && left_out[0].contains(&format!("`{name}`"))
                && left_out[0].contains(why),
            "{why}: {}",
            left_out[0]
        );
        w.assert_settled(why);
    };

    // Too long for `eng`'s declared name alone.
    let mut w = two_folders();
    w.declare("eng", Some(&"e".repeat(50)));
    check(&w, "eng", X, "64 characters", &["ops-release-checks"]);

    // Nothing of the domain name is left for a skill name.
    drop(w);
    let mut w = World::new();
    w.domain("___").domain("ops");
    w.folder("___", X, &[]).folder("ops", X, &[]);
    check(&w, "___", X, "no letter", &["ops-release-checks"]);

    // The name belongs to another skill, which keeps it.
    drop(w);
    let mut w = two_folders();
    w.folder("ops", "eng-release-checks", &[]);
    check(
        &w,
        "eng",
        X,
        "another skill",
        &["eng-release-checks", "ops-release-checks"],
    );
    assert!(w.copies()["eng-release-checks/SKILL.md"].contains("from ops/eng-release-checks"));

    // A built-in skill has it.
    drop(w);
    let mut w = World::new();
    w.domain("crystalline").domain("ops");
    w.folder("crystalline", "routing", &[])
        .folder("ops", "routing", &[]);
    check(&w, "crystalline", "routing", "built-in", &["ops-routing"]);
}

/// Two domains whose names give one prefix: neither can have the name, the
/// third domain is not touched by it.
#[test]
fn two_domains_with_one_prefix_are_both_left_out() {
    let mut w = World::new();
    w.domain("Team.Design").domain("team-design").domain("ops");
    for domain in ["Team.Design", "team-design", "ops"] {
        w.folder(domain, X, &[RUN]);
    }
    let run = w.apply();
    assert_eq!(w.folders(), ["ops-release-checks"]);
    assert_eq!(
        run.notices
            .iter()
            .filter(|n| n.contains("not copied"))
            .count(),
        2,
        "{:?}",
        run.notices
    );
    w.assert_settled("both left out");
}

/// A skill engram that is left out asks for no bytes, ever.
#[test]
fn a_left_out_skill_engram_is_never_fetched() {
    let mut w = two_engrams();
    w.folder("ops", "eng-release-checks", &[]);
    let run = w.apply();
    assert_eq!(
        run.fetched,
        [("ops".to_string(), X.to_string())],
        "only the copied one"
    );
    assert_eq!(w.folders(), ["eng-release-checks", "ops-release-checks"]);
    assert!(w.fetch(true).is_empty());
    w.assert_settled("left out");
}

#[test]
fn a_domain_that_leaves_the_clash_gives_the_other_its_plain_name_back() {
    for (kind, scenario) in CLASHES {
        let mut w = scenario();
        w.apply();
        w.decide("ops", Provision::Deny);
        let run = w.start();
        assert_eq!(w.copies(), copied_as("eng", X, &[], X), "{kind}");
        assert!(
            !run.notices.iter().any(|n| n.contains("each")),
            "{kind}: {run:?}"
        );
        w.assert_settled(kind);
        w.decide("ops", Provision::all());
        w.start();
        assert_eq!(w.copies(), both_prefixed(), "{kind}: allowed again");
        w.assert_settled(kind);
    }
}

#[test]
fn an_edited_prefixed_copy_is_kept_as_bak_when_the_clash_ends() {
    let mut w = two_folders();
    w.apply();
    write(
        &w.skills_folder(),
        "ops-release-checks/SKILL.md",
        "my own text\n",
    );
    w.decide("ops", Provision::Deny);
    w.apply();
    let mut want = copied_as("eng", X, &[], X);
    want.insert(
        "ops-release-checks/SKILL.md.bak".to_string(),
        "my own text\n".to_string(),
    );
    assert_eq!(w.copies(), want);
}

#[test]
fn the_installed_rows_remember_the_source_key_and_digest() {
    let w = two_folders();
    w.apply();
    let rows = w.rows();
    let md = &rows["skills/ops-release-checks/SKILL.md"];
    let source = md.source.as_ref().unwrap();
    assert_eq!(source.key, "skills/release-checks/SKILL.md");
    assert_eq!(source.sha256, hex(skill_md("ops", X).as_bytes()));
    assert_ne!(md.sha256, source.sha256, "the copy carries the new name");
    assert_eq!(
        provision::load(&w.receipt()).unwrap().skill_names["ops"][X].as_deref(),
        Some("ops-release-checks")
    );
}

// --- starts, applies and the daemon --------------------------------------------------

#[test]
fn a_second_apply_and_a_second_start_with_a_clash_change_nothing() {
    for (kind, scenario) in CLASHES {
        let w = scenario();
        w.apply();
        w.assert_settled(kind);
        assert!(w.fetch(true).is_empty(), "{kind}");
        let report = w.apply_engrams(&known(w.listing(&[])));
        assert!(
            report
                .harnesses
                .iter()
                .all(|(_, actions)| actions.is_empty()),
            "{kind}: {report:?}"
        );
        w.assert_settled(kind);
        let before = w.fingerprint();
        assert!(w.start_offline().is_empty(), "{kind}");
        assert_eq!(w.fingerprint(), before, "{kind}: offline");
    }
}

#[test]
fn a_clash_that_appears_fetches_an_unchanged_skill_engram_once_and_then_nothing() {
    let mut w = World::new();
    w.domain("eng").domain("ops");
    w.engram("eng", X, &[RUN]);
    w.apply();
    assert_eq!(w.folders(), [X]);

    w.folder("ops", X, &[]);
    let run = w.start();
    assert_eq!(run.fetched, [("eng".to_string(), X.to_string())]);
    assert_eq!(
        w.copies(),
        all(&[
            copied_as("eng", X, &[RUN], "eng-release-checks"),
            copied_as("ops", X, &[], "ops-release-checks"),
        ])
    );
    w.assert_settled("the clash is settled");
}

/// The bytes do not arrive: the old copy of the skill engram stays whole
/// under its old name, beside the other domain's new folder, and the next
/// start asks again.
#[test]
fn until_the_bytes_come_the_old_copy_stays_whole() {
    let mut w = World::new();
    w.domain("eng").domain("ops");
    w.engram("eng", X, &["empty.txt"]);
    w.engrams[0].2.push(("blank".to_string(), String::new()));
    w.apply();
    w.folder("ops", X, &[RUN]);

    w.start_without_bytes();
    let mut old = copied_as("eng", X, &["empty.txt"], X);
    old.insert(format!("{X}/blank"), String::new());
    old.extend(copied_as("ops", X, &[RUN], "ops-release-checks"));
    assert_eq!(w.copies(), old);

    let run = w.start();
    assert_eq!(run.fetched, [("eng".to_string(), X.to_string())]);
    assert_eq!(w.folders(), ["eng-release-checks", "ops-release-checks"]);
    w.assert_settled("the bytes came");

    // And back: the clash ends, again without the bytes.
    w.drop_folder("ops", X);
    w.start_without_bytes();
    assert_eq!(w.folders(), ["eng-release-checks"]);
    assert_eq!(w.start().fetched.len(), 1);
    assert_eq!(w.folders(), [X]);
    w.assert_settled("plain again");
}

/// A folder that changes hands to a skill engram whose bytes did not come
/// is emptied, never filled with files of both.
#[test]
fn a_folder_that_changes_hands_without_bytes_is_not_mixed() {
    let mut w = two_engrams();
    for (_, _, files) in &mut w.engrams {
        // The same bytes in both domains, and an empty file: both could be
        // written or adopted from a listing of digests alone.
        files.push(("same.txt".to_string(), "from eng/release-checks\n".into()));
    }
    w.engrams[1].2.push(("blank".to_string(), String::new()));
    w.decide("ops", Provision::Deny);
    w.apply();
    assert_eq!(w.folders(), [X]);
    w.decide("ops", Provision::all());
    w.decide("eng", Provision::Deny);
    w.start_without_bytes();
    assert!(
        !w.copies().values().any(|text| text.contains("from eng")),
        "{:?}",
        w.copies()
    );
    w.start();
    assert!(w.copies()["release-checks/SKILL.md"].contains("from ops"));
    w.assert_settled("the new owner");
}

#[test]
fn without_a_daemon_a_prefixed_folder_skill_keeps_its_prefix() {
    let mut w = one_of_each();
    w.apply();
    let before = w.copies();
    assert!(w.start_offline().is_empty(), "nothing to do offline");

    // Something else changes, so an apply runs without a listing.
    w.folder("eng", "deploy", &[]);
    w.start_offline();
    let mut want = before.clone();
    want.extend(copied_as("eng", "deploy", &[], "deploy"));
    assert_eq!(w.copies(), want);
    w.apply_engrams(&EngramSkills::Unknown);
    assert_eq!(w.copies(), want);
    let offline = w.status(&EngramSkills::Unknown);
    assert_eq!((offline.drift, offline.orphaned), (0, 0));
    w.assert_settled("the daemon is back");
}

/// Without a daemon a clash appears: the folder skill gets its prefix, the
/// skill engram's copy stays where it is until a daemon has its bytes.
#[test]
fn a_clash_that_appears_without_a_daemon_is_settled_by_the_next_one() {
    let mut w = World::new();
    w.domain("eng").domain("ops");
    w.engram("eng", X, &[RUN]);
    w.apply();
    w.folder("ops", X, &[]);
    w.start_offline();
    assert_eq!(
        w.copies(),
        all(&[
            copied_as("eng", X, &[RUN], X),
            copied_as("ops", X, &[], "ops-release-checks"),
        ])
    );
    let before = w.fingerprint();
    assert!(w.start_offline().is_empty(), "no work offline twice");
    assert_eq!(w.fingerprint(), before);

    assert_eq!(w.start().fetched.len(), 1);
    assert_eq!(w.folders(), ["eng-release-checks", "ops-release-checks"]);
    w.assert_settled("settled");
}

/// Without a daemon a skill engram's new name becomes unusable: its copy
/// stays, and the next start with a daemon takes it away, though no digest
/// and no name changed between the two.
#[test]
fn a_copy_left_out_without_a_daemon_goes_with_the_next_one() {
    let mut w = two_engrams();
    w.apply();
    w.folder("ops", "eng-release-checks", &[]);
    w.start_offline();
    assert!(w.copies()["eng-release-checks/SKILL.md"].contains("from eng/release-checks"));
    w.start();
    assert!(w.copies()["eng-release-checks/SKILL.md"].contains("from ops/eng-release-checks"));
    assert_eq!(w.folders(), ["eng-release-checks", "ops-release-checks"]);
    w.assert_settled("the kept copy is gone");
}

#[test]
fn the_first_session_start_after_0_38_1_repairs_a_mixed_skill_folder() {
    for (kind, scenario) in CLASHES {
        let w = scenario();
        w.install_as_0_38_1();
        assert!(w.copies()["release-checks/SKILL.md"].contains("from eng"));
        assert!(w.copies()["release-checks/scripts/run.sh"].contains("from ops"));
        w.start();
        assert_eq!(w.copies(), both_prefixed(), "{kind}");
        w.assert_settled(kind);
    }
    // Without a daemon the folder skills alone are repaired the same way.
    let w = two_folders();
    w.install_as_0_38_1();
    w.start_offline();
    assert_eq!(w.copies(), both_prefixed());
    drop(w);
    // With one skill engram in it, the folder is no longer mixed offline
    // and whole again with the next daemon.
    for scenario in [one_of_each, two_engrams] {
        let w = scenario();
        w.install_as_0_38_1();
        w.start_offline();
        w.assert_never_mixed("offline");
        w.start();
        assert_eq!(w.copies(), both_prefixed());
        w.assert_settled("the daemon is back");
    }
}

#[test]
fn a_changed_domain_name_renames_the_copies_at_the_next_start() {
    for (kind, scenario) in CLASHES {
        let mut w = scenario();
        w.apply();
        w.declare("ops", Some("operations"));
        w.start();
        let want = all(&[
            copied_as("eng", X, &[], "eng-release-checks"),
            copied_as("ops", X, &[RUN], "operations-release-checks"),
        ]);
        assert_eq!(w.copies(), want, "{kind}");
        w.assert_settled(kind);
    }
}

#[test]
fn a_renamed_domain_keeps_its_copies_tracked() {
    for (kind, scenario) in CLASHES {
        let mut w = scenario();
        w.apply();
        let mut receipt = provision::load(&w.receipt()).unwrap();
        assert!(receipt.rename_domain("ops", "operations"));
        assert!(!receipt.skill_names.contains_key("ops"));
        provision::save(&w.receipt(), &receipt).unwrap();
        let entry = w.global.domains.shift_remove("ops").unwrap();
        w.global.domains.insert("operations".to_string(), entry);
        for engram in w.engrams.iter_mut().filter(|e| e.0 == "ops") {
            engram.0 = "operations".to_string();
        }
        w.start();
        assert_eq!(
            w.folders(),
            ["eng-release-checks", "operations-release-checks"],
            "{kind}"
        );
        w.assert_never_mixed(kind);
        w.assert_settled(kind);
    }
}

// --- status, delivery and shared folders ---------------------------------------------

#[test]
fn status_counts_no_drift_on_renamed_copies() {
    for (kind, scenario) in CLASHES {
        let mut w = scenario();
        w.apply();
        for engrams in [known(w.listing(&[])), EngramSkills::Unknown] {
            let status = w.status(&engrams);
            assert_eq!(
                (status.drift, status.orphaned, status.edited, status.missing),
                (0, 0, 0, 0),
                "{kind}"
            );
        }
        // The keys stay the source's.
        w.folder("ops", "deploy", &[]);
        let report = provision::status(
            &w.global,
            &w.receipt(),
            &w.harnesses,
            &[],
            &known(w.listing(&[])),
            &no_env(),
        )
        .unwrap();
        for domain in &report.domains {
            assert!(
                domain
                    .artifacts
                    .iter()
                    .all(|a| [X, "deploy"].contains(&a.name.as_str())),
                "{kind}: {domain:?}"
            );
        }
    }
}

#[test]
fn a_skill_made_optional_during_a_clash_is_still_named_once() {
    let w = two_folders();
    w.apply();
    write(
        w.dirs["ops"].path(),
        "skills/release-checks/SKILL.md",
        "---\nname: release-checks\nmetadata:\n  provision: optional\n---\n\nfrom ops\n",
    );
    let run = w.start();
    assert!(
        run.notices
            .iter()
            .any(|n| n.contains("`skills/release-checks`") && n.contains("now optional")),
        "{run:?}"
    );
    assert_eq!(w.copies(), copied_as("eng", X, &[], X));
}

#[test]
fn mcp_delivery_retires_the_prefixed_copies_and_files_bring_them_back() {
    for (kind, scenario) in CLASHES {
        let mut w = scenario();
        w.apply();
        w.over_mcp = vec![Codex];
        let run = w.start();
        assert!(w.copies().is_empty(), "{kind}: {:?}", w.copies());
        assert!(
            !run.notices.iter().any(|n| n.contains("`eng-")),
            "{kind}: no file, no notice about names: {run:?}"
        );
        w.over_mcp = Vec::new();
        w.start();
        assert_eq!(w.copies(), both_prefixed(), "{kind}");
        w.assert_settled(kind);
    }
}

/// Codex and Gemini share `~/.agents/skills`; Codex leaves, Gemini takes the
/// prefixed copies over without a write or a fetch.
#[test]
fn a_shared_folder_changes_its_owner_with_the_prefixed_copies_in_place() {
    for (kind, scenario) in CLASHES {
        let mut w = scenario();
        w.harnesses = vec![Codex, Gemini];
        w.apply();
        assert_eq!(w.copies(), both_prefixed(), "{kind}");
        w.harnesses = vec![Gemini];
        let run = w.start();
        assert!(run.fetched.is_empty(), "{kind}: {run:?}");
        assert_eq!(w.copies(), both_prefixed(), "{kind}");
        let state = provision::load(&w.receipt()).unwrap();
        assert!(
            state.harnesses["gemini"]
                .files
                .contains_key("skills/ops-release-checks/SKILL.md"),
            "{kind}"
        );
        w.assert_settled(kind);
    }
}

/// Cursor reads Claude Code's folder; Claude Code leaves, so its prefixed
/// copies are retired there and Cursor writes its own.
#[test]
fn a_covered_harness_gets_the_prefixed_copies_when_its_cover_leaves() {
    for (kind, scenario) in CLASHES {
        let mut w = scenario();
        w.engram("eng", "alone", &[]);
        let expected = all(&[both_prefixed(), copied_as("eng", "alone", &[], "alone")]);
        w.harnesses = vec![ClaudeCode, Cursor];
        w.apply();
        let claude = w.home.path().join(".claude/skills");
        assert_eq!(copies_in(&claude), expected, "{kind}");
        w.harnesses = vec![Cursor];
        w.start();
        // Cursor is in the receipt already, so the first start asks for no
        // bytes of a skill engram and the second one does, clash or not.
        // `alone` clashes with nothing and waits the same way.
        w.start();
        assert!(copies_in(&claude).is_empty(), "{kind}");
        let cursor = crystalline_core::harness::artifact_base(
            Cursor,
            crystalline_core::ArtifactType::Skills,
        )
        .unwrap()
        .unwrap();
        assert_eq!(copies_in(&cursor), expected, "{kind}");
    }
}

// --- the invariant -------------------------------------------------------------------

/// A small deterministic number source, so a failure can be run again.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % sides
    }
}

/// Over many sets of domains and many steps (decisions, declared names,
/// lost daemons, lost bytes), no skill folder ever holds files of two
/// domains, and one start with a daemon settles every one of them.
#[test]
fn no_skill_folder_ever_holds_files_of_two_domains() {
    const DOMAINS: [&str; 5] = ["eng", "ops", "Team.Design", "team-design", "ops-x"];
    const SKILLS: [&str; 7] = [
        "x",
        "X",
        "eng-x",
        "ops-x",
        "x-x",
        "team-design-x",
        "ops-ops-x",
    ];
    for seed in 0..60u64 {
        let mut dice = Dice(seed);
        let mut w = World::new();
        for domain in DOMAINS.iter().take(2 + dice.roll(4)) {
            w.domain(domain);
            for name in SKILLS {
                // `x` and `X` are one folder on a disk that ignores case.
                let taken = name == "X" && w.dirs[*domain].path().join("skills/x").exists();
                match dice.roll(4) {
                    0 if !taken => {
                        let own = format!("{domain}.txt");
                        w.folder(domain, name, &[&own]);
                    }
                    1 if name != "X" => {
                        let own = format!("{domain}.sh");
                        w.engram(domain, name, &[&own]);
                    }
                    _ => {}
                }
            }
        }
        let domains: Vec<String> = w.global.domains.keys().cloned().collect();
        // Two spellings of one name in one domain are that domain's own mix,
        // which 0.38.1 could leave and which no rule here speaks of.
        let twins = domains.iter().any(|d| {
            w.dirs[d].path().join("skills/X").exists()
                && w.engrams
                    .iter()
                    .any(|(domain, name, _)| domain == d && name == "x")
        });
        if dice.roll(3) == 0 && !twins {
            w.install_as_0_38_1();
        }
        for step in 0..8 {
            let domain = domains[dice.roll(domains.len())].clone();
            match dice.roll(4) {
                0 => w.decide(&domain, Provision::Deny),
                1 => w.decide(&domain, Provision::all()),
                2 => {
                    let names = [None, Some("eng"), Some("crew"), Some("ops-x")];
                    w.declare(&domain, names[dice.roll(4)]);
                }
                _ => {}
            }
            let how = match dice.roll(4) {
                0 => {
                    w.start_offline();
                    "offline"
                }
                1 => {
                    w.start_without_bytes();
                    "without bytes"
                }
                2 => {
                    w.apply();
                    "apply"
                }
                _ => {
                    w.start();
                    "start"
                }
            };
            let when = format!("seed {seed}, step {step} ({how})");
            // A machine from 0.38.1 may start mixed until its first apply.
            if provision::load(&w.receipt()).is_ok_and(|r| !r.harnesses.is_empty()) {
                w.assert_never_mixed(&when);
            }
        }
        w.start();
        w.assert_never_mixed(&format!("seed {seed}, the end"));
        if !w
            .global
            .domains
            .values()
            .any(|e| e.provision == Some(Provision::all()))
        {
            // With nothing allowed a start leaves the copies to an explicit
            // apply, which a `provision deny` runs itself.
            w.apply();
        }
        w.assert_settled(&format!("seed {seed}"));
        w.assert_complete(&format!("seed {seed}"));
    }
}

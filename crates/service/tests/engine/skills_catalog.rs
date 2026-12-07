//! The engine's skill catalog: which skills a caller is served, in what
//! order, and how a domain's config.yaml decision and the caller's read access
//! narrow them.
//!
//! One engine per decision: `registered_domain_entries` keeps the startup
//! snapshot ahead of a config.yaml re-read, so a decision changed on a live
//! engine would not be seen, and `Engine::provision` cannot write "undecided".

use std::sync::Arc;

use crystalline_core::config::{DomainEntry, GlobalConfig, Provision};
use crystalline_core::served_skill::built_in_skills;
use crystalline_core::{ServedSkill, SkillOrigin};
use crystalline_index::TursoStore;
use crystalline_service::{Engine, Scope, read_limit};
use tokio::sync::Mutex;

/// A skill folder: its name and whether its frontmatter marks it optional.
type Skill<'a> = (&'a str, bool);

fn skill_md(name: &str, optional: bool) -> String {
    let metadata = if optional {
        "metadata:\n  provision: optional\n"
    } else {
        ""
    };
    format!("---\nname: {name}\ndescription: The {name} skill.\n{metadata}---\n\n# {name}\n")
}

fn manifest(d: &str) -> String {
    format!(
        "---\ntype: manifest\ntitle: {d}\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {d}\n\n## Scope\n\n- Everything about {d}\n\n## When to Use\n\n- Route here for {d} questions\n"
    )
}

/// Domains `eng` and `ops`, registered in that order, each shipping the named
/// skills, each with the decision `decisions` names for it and
/// `Some(Provision::all())` otherwise. `with_virtual` registers a virtual
/// domain `notes` after them, decided `true`.
async fn build(
    decisions: &[(&str, Option<Provision>)],
    skills: &[(&str, &[Skill<'_>])],
    with_virtual: bool,
) -> (tempfile::TempDir, Arc<Engine>) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();
    for d in ["eng", "ops"] {
        let dir = root.join(d);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MANIFEST.md"), manifest(d)).unwrap();
        for (_, names) in skills.iter().filter(|(domain, _)| *domain == d) {
            for (name, optional) in names.iter() {
                let md = skill_md(name, *optional);
                crate::support::write_provisioned_skill(&dir, name, &[("SKILL.md", md.as_bytes())]);
            }
        }
        let mut entry = DomainEntry::file(dir);
        entry.provision = decisions
            .iter()
            .find(|(domain, _)| *domain == d)
            .map_or(Some(Provision::all()), |(_, decision)| decision.clone());
        cfg.domains.insert(d.to_string(), entry);
    }
    if with_virtual {
        let mut entry = DomainEntry::virtual_domain();
        entry.provision = Some(Provision::all());
        cfg.domains.insert("notes".to_string(), entry);
    }
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(Mutex::new(store)),
        cfg,
        None,
        Some(config_path),
    ));
    engine.sync(None).await.unwrap();
    (tmp, engine)
}

async fn engine_with(
    decisions: &[(&str, Option<Provision>)],
    skills: &[(&str, &[Skill<'_>])],
) -> (tempfile::TempDir, Arc<Engine>) {
    build(decisions, skills, false).await
}

const ENG_AND_OPS: &[(&str, &[Skill<'static>])] = &[
    ("eng", &[("zeta", false), ("alpha", false)]),
    ("ops", &[("beta", false)]),
];

const ENG_WITH_OPTIONAL: &[(&str, &[Skill<'static>])] =
    &[("eng", &[("alpha", false), ("beta", false), ("opt", true)])];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn served_skills_list_built_ins_then_domains_in_registration_order() {
    let (_tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let skills = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    let uris: Vec<String> = skills.iter().map(ServedSkill::uri).collect();
    let builtins = built_in_skills().len();
    assert_eq!(builtins, 6);
    assert_eq!(
        &uris[builtins..],
        [
            "skill://domain/eng/alpha/SKILL.md",
            "skill://domain/eng/zeta/SKILL.md",
            "skill://domain/ops/beta/SKILL.md",
        ]
    );
    assert!(
        skills[..builtins]
            .iter()
            .all(|s| s.origin == SkillOrigin::BuiltIn)
    );
    assert!(!uris.iter().any(|u| u.contains("crystalline-intelligence")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn served_skill_finds_one_by_prefix_and_name() {
    let (_tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let all = Scope::Unrestricted;
    assert!(
        engine
            .served_skill(&all, "builtin", "crystalline-routing")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .served_skill(&all, "builtin", "crystalline-intelligence")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        engine
            .served_skill(&all, "domain/eng", "alpha")
            .await
            .unwrap()
            .unwrap()
            .uri(),
        "skill://domain/eng/alpha/SKILL.md"
    );
    assert!(
        engine
            .served_skill(&all, "domain/eng", "nonesuch")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .served_skill(&all, "domain/nosuchdomain", "alpha")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .served_skill(&all, "elsewhere", "alpha")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_config_decision_selects_domain_skills() {
    let domain_names = |skills: Vec<ServedSkill>| {
        skills
            .into_iter()
            .filter(|s| s.origin != SkillOrigin::BuiltIn)
            .map(|s| s.name)
            .collect::<Vec<_>>()
    };
    let cases: [(Option<Provision>, Vec<&str>); 5] = [
        // Undecided: none, also for the machine owner.
        (None, vec![]),
        (Some(Provision::Deny), vec![]),
        // The optional skill is left out of a plain `true`.
        (Some(Provision::all()), vec!["alpha", "beta"]),
        (
            Some(Provision::All {
                except: vec!["skills/beta".into()],
                also: vec!["skills/opt".into()],
            }),
            vec!["alpha", "opt"],
        ),
        (
            Some(Provision::Only(vec!["skills/beta".into()])),
            vec!["beta"],
        ),
    ];
    for (decision, expected) in cases {
        let (_tmp, engine) = engine_with(&[("eng", decision.clone())], ENG_WITH_OPTIONAL).await;
        assert_eq!(
            domain_names(engine.served_skills(&Scope::Unrestricted).await.unwrap()),
            expected,
            "{decision:?}"
        );
    }
    let (_tmp, engine) = engine_with(&[("eng", None)], ENG_WITH_OPTIONAL).await;
    assert!(
        engine
            .served_skill(&Scope::Unrestricted, "domain/eng", "alpha")
            .await
            .unwrap()
            .is_none()
    );
    // The unfiltered seam still sees every readable domain skill, undecided or not.
    let all: Vec<String> = engine
        .all_domain_skills(&Scope::Unrestricted)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.qualified_name())
        .collect();
    assert_eq!(all, ["eng/alpha", "eng/beta", "eng/opt"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_virtual_domain_serves_no_skills() {
    let (_tmp, engine) = build(&[], ENG_AND_OPS, true).await;
    let skills = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    assert!(skills.iter().all(|s| s.prefix != "domain/notes"));
    assert!(skills.iter().any(|s| s.prefix == "domain/eng"));
    assert!(
        engine
            .all_domain_skills(&Scope::Unrestricted)
            .await
            .unwrap()
            .iter()
            .all(|s| s.prefix != "domain/notes")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn served_skills_leave_out_a_domain_the_read_limit_hides() {
    let (_tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let limit = || {
        Some(read_limit::Limit {
            hidden: ["eng".to_string()].into(),
            unattended: true,
            ..Default::default()
        })
    };
    let skills = read_limit::within(limit(), engine.served_skills(&Scope::Unrestricted))
        .await
        .unwrap();
    assert!(
        skills.iter().all(|s| s.prefix != "domain/eng")
            && skills.iter().any(|s| s.prefix == "domain/ops")
    );
    assert!(
        read_limit::within(
            limit(),
            engine.served_skill(&Scope::Unrestricted, "domain/eng", "alpha")
        )
        .await
        .unwrap()
        .is_none()
    );
}

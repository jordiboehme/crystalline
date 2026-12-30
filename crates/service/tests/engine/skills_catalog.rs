//! The engine's skill catalog: which skills a caller is served, in what
//! order, and how a domain's config.yaml decision and the caller's read access
//! narrow them.
//!
//! One engine per decision: `registered_domain_entries` keeps the startup
//! snapshot ahead of a config.yaml re-read, so a decision changed on a live
//! engine would not be seen, and `Engine::provision` cannot write "undecided".

use std::sync::Arc;

use crate::support::Recording;
use crystalline_core::config::{DomainEntry, GlobalConfig, Provision};
use crystalline_core::served_skill::built_in_skills;
use crystalline_core::{ServedSkill, SkillOrigin};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::subscribers::ListSubscribers;
use crystalline_service::{Engine, Scope, read_limit};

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
    // A state directory, so a rename or a removal reaches its journal.
    let engine = Arc::new(
        Engine::new(
            Arc::new(StoreLock::new(store)),
            cfg,
            None,
            Some(config_path),
        )
        .with_state_dir(root.join("state")),
    );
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_moved_reports_only_a_change() {
    let subs = Arc::new(ListSubscribers::default());
    let _g = ListSubscribers::register_scoped(
        &subs,
        Arc::new(Recording::default()),
        Scope::Unrestricted,
        Some("a".into()),
    );
    let (id, _) = subs.scoped()[0].clone();
    assert!(!subs.skills_moved(id, "a".into()));
    assert!(subs.skills_moved(id, "b".into()));
    assert!(!subs.skills_moved(id, "b".into()));
    assert!(
        !subs.skills_moved(id + 1, "c".into()),
        "an id nobody holds never moves"
    );
}

/// A sink registered the old way has no scope, so it is never told about
/// skills, and a dropped guard takes its entry with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_scoped_entry_is_recomputed() {
    let subs = Arc::new(ListSubscribers::default());
    let plain = ListSubscribers::register(&subs, Arc::new(Recording::default()));
    assert!(subs.scoped().is_empty());
    let scoped = ListSubscribers::register_scoped(
        &subs,
        Arc::new(Recording::default()),
        Scope::Anonymous,
        Some("a".into()),
    );
    assert_eq!(subs.scoped().len(), 1);
    assert_eq!(subs.len(), 2);
    drop(scoped);
    assert!(subs.scoped().is_empty());
    drop(plain);
    assert!(subs.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_announce_tells_a_subscriber_once_when_its_skills_move() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let sink = Arc::new(Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    engine.announce_skills_changed().await;
    assert_eq!(sink.resources(), 0, "nothing moved since it registered");
    let md = skill_md("gamma", false);
    crate::support::write_provisioned_skill(
        &tmp.path().join("ops"),
        "gamma",
        &[("SKILL.md", md.as_bytes())],
    );
    engine.announce_skills_changed().await;
    assert_eq!(sink.resources(), 1);
    engine.announce_skills_changed().await;
    assert_eq!(sink.resources(), 1, "the same list is not announced twice");
    assert_eq!(sink.tools(), 0, "a skill change is no tool change");
}

/// Removing a domain that serves a skill moves the list of every
/// subscriber that was served it, and the subscriber is told. The
/// announcement runs after the removal let go of its domain guards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removing_a_domain_with_a_served_skill_tells_a_subscriber() {
    let (_tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let sink = Arc::new(Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    engine
        .unregister_domain("ops", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(sink.resources(), 1);
    let uris: Vec<String> = engine
        .served_skills(&Scope::Unrestricted)
        .await
        .unwrap()
        .iter()
        .map(ServedSkill::uri)
        .collect();
    assert!(!uris.iter().any(|u| u.contains("/ops/")), "{uris:?}");
}

/// An entry whose seed could not be read is told at the next announce and
/// records the list then. An entry still seeding is left alone by every
/// announce until its registration records its first list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unseeded_entry_is_told_once_and_a_seeding_one_is_left_alone() {
    let subs = Arc::new(ListSubscribers::default());
    let _g = ListSubscribers::register_scoped(
        &subs,
        Arc::new(Recording::default()),
        Scope::Unrestricted,
        None,
    );
    let (id, _) = subs.scoped()[0].clone();
    assert!(
        subs.skills_moved(id, "a".into()),
        "an unseeded entry is told"
    );
    assert!(!subs.skills_moved(id, "a".into()), "and records the list");
    let seeding = ListSubscribers::register_seeding(
        &subs,
        Arc::new(Recording::default()),
        Scope::Unrestricted.into(),
    );
    assert!(!subs.skills_moved(seeding.id(), "a".into()), "left alone");
    subs.seed(seeding.id(), Some("a".into()));
    assert!(!subs.skills_moved(seeding.id(), "a".into()));
    assert!(subs.skills_moved(seeding.id(), "b".into()));
}

/// A subscriber's list is computed under the read limit its session had
/// when it subscribed, so a skill that appears in a domain that limit hides
/// tells it nothing, while a subscriber with no limit is told; a skill in a
/// domain it may read tells it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscriber_is_told_only_about_domains_its_read_limit_shows() {
    use crystalline_service::subscribers::SkillReader;
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let open = Arc::new(Recording::default());
    let _open = engine
        .register_list_sink(open.clone(), Scope::Unrestricted)
        .await;
    let limited = Arc::new(Recording::default());
    let _limited = engine
        .register_list_sink(
            limited.clone(),
            SkillReader {
                scope: Scope::Unrestricted,
                limit: Some(read_limit::Limit {
                    hidden: ["eng".to_string()].into(),
                    unattended: true,
                    ..Default::default()
                }),
            },
        )
        .await;
    let gamma = skill_md("gamma", false);
    crate::support::write_provisioned_skill(
        &tmp.path().join("eng"),
        "gamma",
        &[("SKILL.md", gamma.as_bytes())],
    );
    engine.announce_skills_changed().await;
    assert_eq!(open.resources(), 1, "the control is told about eng");
    assert_eq!(limited.resources(), 0, "eng is hidden from the limited one");
    let delta = skill_md("delta", false);
    crate::support::write_provisioned_skill(
        &tmp.path().join("ops"),
        "delta",
        &[("SKILL.md", delta.as_bytes())],
    );
    engine.announce_skills_changed().await;
    assert_eq!((open.resources(), limited.resources()), (2, 1));
}

/// A caller served the built-ins only (an agent outside its run, or the
/// extension off) subscribes with no reader: it is never told about a
/// skill, and still hears a tool list change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_built_ins_only_subscriber_is_never_told_about_a_skill() {
    use crystalline_service::subscribers::SkillAudience;
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let control = Arc::new(Recording::default());
    let _control = engine
        .register_list_sink(control.clone(), Scope::Unrestricted)
        .await;
    let built_ins = Arc::new(Recording::default());
    let _built_ins = engine
        .register_list_sink(built_ins.clone(), SkillAudience::BuiltInsOnly)
        .await;
    let gamma = skill_md("gamma", false);
    crate::support::write_provisioned_skill(
        &tmp.path().join("ops"),
        "gamma",
        &[("SKILL.md", gamma.as_bytes())],
    );
    engine.announce_skills_changed().await;
    assert_eq!(control.resources(), 1);
    assert_eq!(built_ins.resources(), 0);
    engine.list_subscribers().notify_tool_list_changed().await;
    assert_eq!(built_ins.tools(), 1, "it still hears the tool list");
}

/// A full sync that finds the skill folders as they were and changes no row
/// re-reads no skill: a skill file rewritten to the same size with its old
/// modification time is not seen, until its time moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_sync_that_found_nothing_reads_no_skill() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let sink = Arc::new(Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    engine.sync(None).await.unwrap();
    assert_eq!(sink.resources(), 0, "nothing moved");
    let file = tmp.path().join("ops/skills/beta/SKILL.md");
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("The beta", "One beta")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    engine.sync(None).await.unwrap();
    assert_eq!(sink.resources(), 0, "the folders look as they were");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(modified + std::time::Duration::from_secs(5))
        .unwrap();
    engine.sync(None).await.unwrap();
    assert_eq!(sink.resources(), 1, "a changed folder is read again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_announce_inside_a_read_limit_is_fingerprinted_without_it() {
    let (_tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let sink = Arc::new(Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let limit = Some(read_limit::Limit {
        hidden: ["eng".to_string()].into(),
        unattended: true,
        ..Default::default()
    });
    read_limit::within(limit, engine.announce_skills_changed()).await;
    assert_eq!(
        sink.resources(),
        0,
        "a limit that hides eng must not move an unlimited subscriber's list"
    );
}

/// A targeted pass announces only when one of its paths can move a skill: the
/// MANIFEST or a file under the domain's skills folder. An ordinary engram
/// write does not re-read every skill.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_targeted_pass_announces_only_for_a_skill_path() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let sink = Arc::new(Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let ops = tmp.path().join("ops");
    let md = skill_md("gamma", false);
    crate::support::write_provisioned_skill(&ops, "gamma", &[("SKILL.md", md.as_bytes())]);
    std::fs::write(
        ops.join("note.md"),
        "---\ntype: note\ntitle: Note\npermalink: note\nstatus: current\n---\n\n# Note\n",
    )
    .unwrap();
    engine
        .sync_paths("ops", vec!["note.md".to_string()])
        .await
        .unwrap();
    assert_eq!(sink.resources(), 0, "an engram path is not a skill path");
    engine
        .sync_paths("ops", vec!["skills/gamma/SKILL.md".to_string()])
        .await
        .unwrap();
    assert_eq!(sink.resources(), 1);
}

/// A virtual domain has no skills folder, but its skill engrams are served,
/// with their files, under its name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_virtual_domain_serves_its_skill_engrams() {
    let (_tmp, engine) = build(&[], ENG_AND_OPS, true).await;
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "notes".to_string(),
            title: "Harbour tides".to_string(),
            content: Some(
                "## Steps\n\nRead the [table](../assets/skills/harbour-tides/table.txt)."
                    .to_string(),
            ),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("skill".to_string()),
            tags: vec!["notes".to_string()],
            status: None,
            metadata: Some(serde_json::json!({
                "name": "harbour-tides",
                "description": "Reads the harbour tide table.",
                "version": "1.0.0"
            })),
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    engine
        .attachment_write(
            "notes",
            "assets/skills/harbour-tides/table.txt",
            b"high water 06:12\n".to_vec(),
        )
        .await
        .unwrap();
    let skill = engine
        .served_skill(&Scope::Unrestricted, "domain/notes", "harbour-tides")
        .await
        .unwrap()
        .expect("the virtual domain's skill engram is served");
    assert!(matches!(skill.origin, SkillOrigin::Engram { .. }));
    assert_eq!(
        skill
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        ["SKILL.md", "table.txt"]
    );
    let listed: Vec<String> = engine
        .served_skills(&Scope::Unrestricted)
        .await
        .unwrap()
        .iter()
        .map(ServedSkill::uri)
        .collect();
    assert!(
        listed.contains(&"skill://domain/notes/harbour-tides/SKILL.md".to_string()),
        "{listed:?}"
    );
}

/// A finished skill engram named `name` at `permalink`.
fn skill_engram_md(name: &str, permalink: &str) -> String {
    format!(
        "---\ntype: skill\ntitle: {permalink}\npermalink: {permalink}\nstatus: stable\nname: {name}\ndescription: The {name} skill engram.\nversion: 1.0.0\n---\n\n# {name}\n\nDo it.\n"
    )
}

/// A skill engram wins the name it shares with a folder skill, and of two
/// skill engrams with one name (a merge can bring that in) the one at the
/// smaller path is served. Each name is served once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_engram_wins_its_name_and_the_smaller_path_wins_between_engrams() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let eng = tmp.path().join("eng");
    for (rel, name, permalink) in [
        ("agent-skills/alpha.md", "alpha", "agent-skills/alpha"),
        ("b/dup.md", "dup", "b/dup"),
        ("a/dup.md", "dup", "a/dup"),
    ] {
        let abs = eng.join(rel);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        std::fs::write(abs, skill_engram_md(name, permalink)).unwrap();
    }
    engine.sync(Some("eng")).await.unwrap();
    let skills = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    let eng_skills: Vec<(&str, &SkillOrigin)> = skills
        .iter()
        .filter(|s| s.prefix == "domain/eng")
        .map(|s| (s.name.as_str(), &s.origin))
        .collect();
    assert_eq!(
        eng_skills.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        ["alpha", "dup", "zeta"],
        "engrams first by name, then the folder skills left: {eng_skills:?}"
    );
    assert!(
        matches!(eng_skills[0].1, SkillOrigin::Engram { permalink, .. } if permalink == "agent-skills/alpha")
    );
    assert!(
        matches!(eng_skills[1].1, SkillOrigin::Engram { permalink, .. } if permalink == "a/dup")
    );
    let alpha = engine
        .served_skill(&Scope::Unrestricted, "domain/eng", "alpha")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(alpha.origin, SkillOrigin::Engram { .. }));
}

/// A skill engram whose optional Agent Skills key has the wrong shape (here
/// `allowed-tools` as a list) carries a `K002` finding, so it is not served;
/// the same engram with the tools as one text is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_engram_with_a_listed_allowed_tools_is_not_served() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let eng = tmp.path().join("eng");
    let with_tools = |name: &str, tools: &str| {
        skill_engram_md(name, &format!("agent-skills/{name}"))
            .replace("version: 1.0.0\n", &format!("version: 1.0.0\n{tools}"))
    };
    std::fs::create_dir_all(eng.join("agent-skills")).unwrap();
    std::fs::write(
        eng.join("agent-skills/listed.md"),
        with_tools("listed", "allowed-tools:\n- Bash\n"),
    )
    .unwrap();
    std::fs::write(
        eng.join("agent-skills/spaced.md"),
        with_tools("spaced", "allowed-tools: Bash Read\n"),
    )
    .unwrap();
    engine.sync(Some("eng")).await.unwrap();
    let skills = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    let names: Vec<&str> = skills
        .iter()
        .filter(|s| s.prefix == "domain/eng")
        .map(|s| s.name.as_str())
        .collect();
    assert!(names.contains(&"spaced"), "{names:?}");
    assert!(!names.contains(&"listed"), "{names:?}");
}

/// Wait up to five seconds for `sink` to have been told `n` times.
async fn told(sink: &Recording, n: usize) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while sink.resources() < n {
        if std::time::Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    true
}

/// An import into a virtual domain (the transfer verb an archive import of a
/// virtual domain runs too) writes rows and files with no announce of its
/// own; the skill watch hears it, and a subscriber is told about the skill
/// engram it brought in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_into_a_virtual_domain_is_announced() {
    let (tmp, engine) = build(&[], ENG_AND_OPS, true).await;
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(Recording::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let src = tmp.path().join("export");
    std::fs::create_dir_all(src.join("agent-skills")).unwrap();
    std::fs::create_dir_all(src.join("assets/skills/tide")).unwrap();
    std::fs::write(
        src.join("agent-skills/tide.md"),
        skill_engram_md("tide", "agent-skills/tide"),
    )
    .unwrap();
    std::fs::write(src.join("assets/skills/tide/run.sh"), "echo tide\n").unwrap();
    engine
        .import_domain("notes", &src, false, false)
        .await
        .unwrap();
    assert!(told(&sink, 1).await, "the import is announced");
    let tide = engine
        .served_skill(&Scope::Unrestricted, "domain/notes", "tide")
        .await
        .unwrap()
        .expect("the imported skill is served");
    assert!(tide.files.iter().any(|f| f.path == "run.sh"), "{tide:?}");
}

/// The decision runs before a skill engram and a folder skill that share a
/// name are weighed: an optional skill engram the decision leaves out does
/// not hide the folder skill of its name, which the decision serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_optional_engram_the_decision_leaves_out_hides_no_folder_skill() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let eng = tmp.path().join("eng");
    std::fs::create_dir_all(eng.join("agent-skills")).unwrap();
    std::fs::write(
        eng.join("agent-skills/alpha.md"),
        skill_engram_md("alpha", "agent-skills/alpha").replace(
            "version: 1.0.0\n",
            "version: 1.0.0\nmetadata:\n  provision: optional\n",
        ),
    )
    .unwrap();
    engine.sync(Some("eng")).await.unwrap();
    let alpha = engine
        .served_skill(&Scope::Unrestricted, "domain/eng", "alpha")
        .await
        .unwrap()
        .expect("the folder skill alpha is served");
    assert!(
        matches!(alpha.origin, SkillOrigin::Folder { .. }),
        "{:?}",
        alpha.origin
    );
    let skills = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    let alphas: Vec<&SkillOrigin> = skills
        .iter()
        .filter(|s| s.prefix == "domain/eng" && s.name == "alpha")
        .map(|s| &s.origin)
        .collect();
    assert!(
        matches!(alphas.as_slice(), [SkillOrigin::Folder { .. }]),
        "{alphas:?}"
    );
}

/// A skills root that is not there (not made yet, or a declaration that
/// climbs out to a folder nobody made) serves nothing and logs nothing, for
/// the machine owner and for any other reader: the containment notice is
/// only for a root that exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_skills_root_logs_no_notice() {
    let (tmp, engine) = engine_with(&[], &[("eng", &[("alpha", false)])]).await;
    let ops = tmp.path().join("ops");
    std::fs::write(
        ops.join("MANIFEST.md"),
        format!(
            "{}\n## Provisioning\n\n- skills: skills\n- skills: ../gone/skills\n",
            manifest("ops")
        ),
    )
    .unwrap();
    engine.sync(Some("ops")).await.unwrap();
    crate::support::accounts_deciding(
        &engine,
        &tmp.path().join("web-auth.db"),
        &["ada"],
        &[("eng", Provision::all()), ("ops", Provision::all())],
    )
    .await;
    let (logs, _guard) = crate::support::capture_logs();
    let reader = Scope::User {
        account: "ada".into(),
        admin: false,
    };
    for scope in [Scope::Unrestricted, reader] {
        let skills = engine.served_skills(&scope).await.unwrap();
        assert!(
            !skills.iter().any(|s| s.prefix == "domain/ops"),
            "{scope:?}"
        );
    }
    let lines = logs.lines();
    assert!(
        !lines.iter().any(|l| l.contains("domain `ops`")),
        "{lines:?}"
    );
}

/// A sink that takes the engine's domain-admin lock inside its notify, the
/// way a subscriber whose answer registers or removes a domain would, and
/// records whether it got the lock within a second.
#[derive(Debug)]
struct TakesDomainAdmin {
    engine: std::sync::Weak<Engine>,
    took: std::sync::Mutex<Vec<bool>>,
}

#[async_trait::async_trait]
impl crystalline_service::subscribers::ToolListSink for TakesDomainAdmin {
    async fn notify_tool_list_changed(&self) -> crystalline_service::subscribers::SinkDelivery {
        crystalline_service::subscribers::SinkDelivery::Delivered
    }

    async fn notify_resource_list_changed(&self) -> crystalline_service::subscribers::SinkDelivery {
        let engine = self.engine.upgrade().expect("the engine is alive");
        let took = tokio::time::timeout(std::time::Duration::from_secs(1), engine.domain_admin())
            .await
            .is_ok();
        self.took.lock().unwrap().push(took);
        crystalline_service::subscribers::SinkDelivery::Delivered
    }
}

/// The skill announce of a domain removal runs once the removal let go of
/// its guards: a subscriber that takes the domain-admin lock while it is
/// told gets it, where an announce under the guard would hold it up for
/// good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_announces_after_it_let_go_of_its_guards() {
    let (_tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let sink = Arc::new(TakesDomainAdmin {
        engine: Arc::downgrade(&engine),
        took: std::sync::Mutex::new(Vec::new()),
    });
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    engine
        .unregister_domain("ops", &Scope::Unrestricted, false, &[])
        .await
        .unwrap();
    assert_eq!(*sink.took.lock().unwrap(), [true]);
}

/// A domain with an origin whose skills declaration climbs out of the domain
/// reads its skills from the origin's artifact mirror, the one base besides
/// the domain folder that counts as inside the domain. So a reader who is
/// not the machine owner is served them too, with no notice logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_origin_domains_mirrored_skills_are_served_to_any_reader() {
    let _scratch = crate::support::ScratchStateDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("platform");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        format!(
            "{}\n## Provisioning\n\n- skills: ../skills\n",
            manifest("platform")
        ),
    )
    .unwrap();
    let mirror = crystalline_core::config::origin_state_dir("platform")
        .unwrap()
        .join("artifacts/skills/mirrored");
    std::fs::create_dir_all(&mirror).unwrap();
    std::fs::write(mirror.join("SKILL.md"), skill_md("mirrored", false)).unwrap();
    let mut entry = DomainEntry::file(dir);
    entry.origin = Some(crystalline_core::config::OriginConfig {
        repo: "acme/platform".into(),
        path: None,
        branch: None,
        poll_secs: None,
    });
    entry.provision = Some(Provision::all());
    let mut cfg = GlobalConfig::default();
    cfg.domains.insert("platform".to_string(), entry);
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        None,
    ));
    engine.sync(None).await.unwrap();
    crate::support::accounts_deciding(
        &engine,
        &tmp.path().join("web-auth.db"),
        &["ada"],
        &[("platform", Provision::all())],
    )
    .await;

    let (logs, _guard) = crate::support::capture_logs();
    let reader = Scope::User {
        account: "ada".into(),
        admin: false,
    };
    for scope in [Scope::Unrestricted, reader] {
        let skills = engine.served_skills(&scope).await.unwrap();
        assert!(
            skills
                .iter()
                .any(|s| s.uri() == "skill://domain/platform/mirrored/SKILL.md"),
            "{scope:?}: {skills:?}"
        );
    }
    let lines = logs.lines();
    assert!(
        !lines.iter().any(|l| l.contains("outside the domain")),
        "{lines:?}"
    );
}

/// A domain registered inside another domain's folder is content of the
/// outer domain too: the outer index holds its engrams, so a reader of the
/// outer domain who may not read the inner one already reads them there. A
/// skills root the outer domain declares inside the inner one lies inside
/// the outer folder, so that reader is served its skills under the outer
/// domain's prefix, and never under the inner one's. Decided by this test
/// (Task 11 sweep): the root rule guards against reaching outside the
/// declaring domain, and this reaches no further than its own index.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_inside_a_nested_domain_is_served_to_a_reader_of_the_outer_one() {
    let tmp = tempfile::tempdir().unwrap();
    let outer = tmp.path().join("outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(
        outer.join("MANIFEST.md"),
        format!(
            "{}\n## Provisioning\n\n- skills: inner/skills\n",
            manifest("outer")
        ),
    )
    .unwrap();
    std::fs::write(inner.join("MANIFEST.md"), manifest("inner")).unwrap();
    std::fs::write(
        inner.join("note.md"),
        "---\ntype: note\ntitle: Inner note\npermalink: note\nstatus: current\n---\n\n# Inner note\n\nOnly for inner.\n",
    )
    .unwrap();
    let folder = inner.join("skills/nested");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("SKILL.md"), skill_md("nested", false)).unwrap();
    let mut cfg = GlobalConfig::default();
    for (name, dir) in [("outer", &outer), ("inner", &inner)] {
        let mut entry = DomainEntry::file(dir.clone());
        entry.provision = Some(Provision::all());
        cfg.domains.insert(name.to_string(), entry);
    }
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Arc::new(Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        None,
    ));
    engine.sync(None).await.unwrap();

    let hides_inner = || {
        Some(read_limit::Limit {
            hidden: ["inner".to_string()].into(),
            unattended: true,
            ..Default::default()
        })
    };
    // What the outer index already shows that reader.
    let read = read_limit::within(
        hides_inner(),
        engine.read_engram(
            &crystalline_service::params::ReadParams {
                identifier: "note".to_string(),
                domain: Some("outer".to_string()),
                ..Default::default()
            },
            &Scope::Unrestricted,
        ),
    )
    .await
    .unwrap();
    assert!(read.to_string().contains("Only for inner."), "{read}");
    let served = read_limit::within(hides_inner(), engine.served_skills(&Scope::Unrestricted))
        .await
        .unwrap();
    let uris: Vec<String> = served.iter().map(ServedSkill::uri).collect();
    assert!(
        uris.iter()
            .any(|u| u == "skill://domain/outer/nested/SKILL.md"),
        "{uris:?}"
    );
    assert!(
        !uris.iter().any(|u| u.starts_with("skill://domain/inner/")),
        "{uris:?}"
    );
}

/// A live audience whose first answer waits for `release`, so a test can
/// commit a change while a registration is reading its seed.
#[derive(Debug)]
struct HeldAudience {
    release: Arc<tokio::sync::Notify>,
    first: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl crystalline_service::subscribers::AudienceSource for HeldAudience {
    async fn audience(&self) -> crystalline_service::subscribers::SkillAudience {
        if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.release.notified().await;
        }
        Scope::Unrestricted.into()
    }
}

/// A change committed while the first subscriber's registration reads its
/// seed is not lost: the entry is in place before the seed is read, the
/// change's announce waits for the seed's turn, and the seed holds the
/// change. So the list the subscriber has recorded is the current one, and
/// a later announce finds nothing to tell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_during_the_first_registration_is_not_lost() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let release = Arc::new(tokio::sync::Notify::new());
    let source = Arc::new(HeldAudience {
        release: release.clone(),
        first: std::sync::atomic::AtomicBool::new(true),
    });
    let sink = Arc::new(Recording::default());
    let registering = {
        let (engine, sink) = (engine.clone(), sink.clone());
        tokio::spawn(async move {
            engine
                .register_list_sink(
                    sink,
                    crystalline_service::subscribers::SkillAudience::Live(source),
                )
                .await
        })
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while engine.list_subscribers().len() != 1 {
        assert!(std::time::Instant::now() < deadline, "registered");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let gamma = skill_md("gamma", false);
    crate::support::write_provisioned_skill(
        &tmp.path().join("ops"),
        "gamma",
        &[("SKILL.md", gamma.as_bytes())],
    );
    let announcing = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.announce_skills_changed().await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    release.notify_one();
    let _guard = registering.await.unwrap();
    announcing.await.unwrap();
    engine.announce_skills_changed().await;
    assert_eq!(sink.resources(), 0, "the seed holds gamma already");
    let skills = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    assert!(skills.iter().any(|s| s.name == "gamma"));
}

/// The first sync of a daemon tells a reader that subscribed before it about
/// a skill that came while nothing ran, as every other sync does, when its
/// walks are in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_sync_announces_a_skill_it_found() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let sink = Arc::new(Recording::default());
    let _guard = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let gamma = skill_md("gamma", false);
    crate::support::write_provisioned_skill(
        &tmp.path().join("ops"),
        "gamma",
        &[("SKILL.md", gamma.as_bytes())],
    );
    drop(engine.first_sync(false).await);
    assert_eq!(sink.resources(), 1);
}

/// A reader subscribed with a read limit is pinned to the domains it could
/// read then: a hidden domain renamed after the subscribe stays hidden, so
/// a skill written there tells it nothing, while the control without a
/// limit is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_domain_renamed_after_the_subscribe_stays_hidden() {
    use crystalline_service::subscribers::SkillReader;
    let _scratch = crate::support::ScratchStateDir::acquire();
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let open = Arc::new(Recording::default());
    let _open = engine
        .register_list_sink(open.clone(), Scope::Unrestricted)
        .await;
    let limited = Arc::new(Recording::default());
    let _limited = engine
        .register_list_sink(
            limited.clone(),
            SkillReader {
                scope: Scope::Unrestricted,
                limit: Some(read_limit::Limit {
                    hidden: ["eng".to_string()].into(),
                    unattended: true,
                    ..Default::default()
                }),
            },
        )
        .await;
    engine
        .rename_domain("eng", "eng2", true, &Scope::Unrestricted)
        .await
        .unwrap();
    let gamma = skill_md("gamma", false);
    crate::support::write_provisioned_skill(
        &tmp.path().join("eng"),
        "gamma",
        &[("SKILL.md", gamma.as_bytes())],
    );
    engine.announce_skills_changed().await;
    assert!(open.resources() >= 1, "the control is told");
    assert_eq!(limited.resources(), 0, "eng2 is eng, hidden from it");
}

/// A domain registered after a limited reader subscribed is hidden from it,
/// as every domain it could not read then: its skills tell the control and
/// not the limited reader.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_domain_registered_after_the_subscribe_stays_hidden() {
    use crystalline_service::subscribers::SkillReader;
    let _scratch = crate::support::ScratchStateDir::acquire();
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let open = Arc::new(Recording::default());
    let _open = engine
        .register_list_sink(open.clone(), Scope::Unrestricted)
        .await;
    let limited = Arc::new(Recording::default());
    let _limited = engine
        .register_list_sink(
            limited.clone(),
            SkillReader {
                scope: Scope::Unrestricted,
                limit: Some(read_limit::Limit {
                    hidden: ["eng".to_string()].into(),
                    unattended: true,
                    ..Default::default()
                }),
            },
        )
        .await;
    let late = tmp.path().join("late");
    std::fs::create_dir_all(&late).unwrap();
    std::fs::write(late.join("MANIFEST.md"), manifest("late")).unwrap();
    let md = skill_md("tardy", false);
    crate::support::write_provisioned_skill(&late, "tardy", &[("SKILL.md", md.as_bytes())]);
    engine
        .domain_add_local(Some("late"), Some(late.to_str().unwrap()))
        .await
        .unwrap();
    engine
        .provision(
            &crystalline_service::engine::ProvisionAction::Allow {
                domain: "late".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    engine.announce_skills_changed().await;
    let served = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    assert!(
        served.iter().any(|s| s.name == "tardy"),
        "the control serves it"
    );
    assert!(open.resources() >= 1, "the control is told");
    assert_eq!(
        limited.resources(),
        0,
        "late was not readable when it subscribed"
    );
}

/// Two skill engrams share a name: the optional one at the smaller path is
/// left out by the decision before the pick, so the other is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_decision_runs_before_two_engrams_of_one_name_are_weighed() {
    let (tmp, engine) = engine_with(&[], ENG_AND_OPS).await;
    let eng = tmp.path().join("eng");
    for (rel, permalink, optional) in [("a/x.md", "a/x", true), ("b/x.md", "b/x", false)] {
        let abs = eng.join(rel);
        std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
        let mut md = skill_engram_md("x", permalink);
        if optional {
            md = md.replace(
                "version: 1.0.0\n",
                "version: 1.0.0\nmetadata:\n  provision: optional\n",
            );
        }
        std::fs::write(abs, md).unwrap();
    }
    engine.sync(Some("eng")).await.unwrap();
    let x = engine
        .served_skill(&Scope::Unrestricted, "domain/eng", "x")
        .await
        .unwrap()
        .expect("x is served");
    assert!(
        matches!(&x.origin, SkillOrigin::Engram { permalink, .. } if permalink == "b/x"),
        "{:?}",
        x.origin
    );
}

/// An import into a virtual domain lands a second skill engram of a name the
/// batch already took, and notes the clash in verify's K006 words.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_import_into_a_virtual_domain_notes_a_skill_name_clash() {
    let (tmp, engine) = build(&[], ENG_AND_OPS, true).await;
    let src = tmp.path().join("export");
    std::fs::create_dir_all(src.join("agent-skills")).unwrap();
    for (file, permalink) in [
        ("tide.md", "agent-skills/tide"),
        ("ebb.md", "agent-skills/ebb"),
    ] {
        std::fs::write(
            src.join("agent-skills").join(file),
            skill_engram_md("tide", permalink),
        )
        .unwrap();
    }
    let outcome = engine
        .import_domain("notes", &src, false, false)
        .await
        .unwrap();
    let clashes: Vec<&str> = outcome["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["skill_clash"].as_str())
        .collect();
    assert_eq!(clashes.len(), 1, "{outcome}");
    assert!(clashes[0].contains("skill name `tide`"), "{outcome}");
    let warnings = outcome["warnings"].to_string();
    assert!(warnings.contains("K006"), "{outcome}");
}

/// Write the skill engram `name` into the virtual domain `notes`, and each
/// of `files` as an attachment of that domain with its path as its bytes.
async fn virtual_skill(engine: &Engine, name: &str, files: &[&str]) {
    let permalink = format!("agent-skills/{name}");
    engine
        .import_domain_files(
            "notes",
            &[(format!("{permalink}.md"), skill_engram_md(name, &permalink))],
            false,
            false,
        )
        .await
        .unwrap();
    for path in files {
        engine
            .attachment_write("notes", path, path.as_bytes().to_vec())
            .await
            .unwrap();
    }
}

/// A virtual domain tells letter case apart, so `foo/` and `Foo/` are two
/// folders that both read as the skill `foo`. The exact spelling is served;
/// of two spellings with no exact one, neither is, and the skill is not
/// served at all. A rename moves the exact folder only, and a rename of the
/// clashing skill is refused, naming both folders.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_folder_in_two_letter_cases_serves_one_spelling_or_none() {
    let (_tmp, engine) = build(&[], ENG_AND_OPS, true).await;
    virtual_skill(
        &engine,
        "foo",
        &["assets/skills/foo/run.sh", "assets/skills/Foo/run.sh"],
    )
    .await;
    virtual_skill(
        &engine,
        "bar",
        &["assets/skills/Bar/run.sh", "assets/skills/BAR/run.sh"],
    )
    .await;

    let foo = engine
        .served_skill(&Scope::Unrestricted, "domain/notes", "foo")
        .await
        .unwrap()
        .expect("the exact folder is served");
    let run: Vec<_> = foo.files.iter().filter(|f| f.path == "run.sh").collect();
    assert_eq!(run.len(), 1, "{foo:?}");
    assert_eq!(run[0].bytes, b"assets/skills/foo/run.sh");
    assert!(
        engine
            .served_skill(&Scope::Unrestricted, "domain/notes", "bar")
            .await
            .unwrap()
            .is_none(),
        "a clash is not served"
    );

    let rename = |identifier: &str, name: &str| crystalline_service::params::EditParams {
        identifier: identifier.to_string(),
        domain: "notes".to_string(),
        operation: "set_frontmatter".to_string(),
        key: Some("name".to_string()),
        value: Some(name.to_string()),
        ..Default::default()
    };
    let receipt = engine
        .edit_engram(&rename("agent-skills/foo", "baz"))
        .await
        .unwrap();
    assert!(receipt.get("skill_files_left").is_none(), "{receipt}");
    let mut paths: Vec<String> = engine
        .attachment_list("notes")
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.path)
        .collect();
    paths.sort();
    assert!(
        paths.contains(&"assets/skills/baz/run.sh".to_string()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"assets/skills/Foo/run.sh".to_string()),
        "{paths:?}"
    );
    assert!(
        !paths.contains(&"assets/skills/foo/run.sh".to_string()),
        "{paths:?}"
    );

    let refused = engine
        .edit_engram(&rename("agent-skills/bar", "qux"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("`assets/skills/BAR/` and `assets/skills/Bar/`"),
        "{refused}"
    );
}

/// Serving, the upload limit and K005 count one folder of a skill: with an
/// exact spelling, the other spelling's files count in none of them, so a
/// skill can take 512 files in `foo/` beside files in `Foo/`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_limits_count_the_folder_serving_reads() {
    let (_tmp, engine) = build(&[], ENG_AND_OPS, true).await;
    let mut files: Vec<String> = (0..511)
        .map(|i| format!("assets/skills/foo/f{i}.txt"))
        .collect();
    files.push("assets/skills/Foo/other.txt".to_string());
    let refs: Vec<&str> = files.iter().map(String::as_str).collect();
    virtual_skill(&engine, "foo", &refs).await;
    let upload = |path: &str| crystalline_service::params::WriteParams {
        path: Some(path.to_string()),
        base64: None,
        domain: "notes".to_string(),
        title: String::new(),
        content: Some("x".to_string()),
        folder: None,
        engram_type: None,
        tags: Vec::new(),
        status: None,
        metadata: None,
        overwrite: false,
        share_link: None,
        model: None,
        expected_checksum: None,
    };
    engine
        .upload_attachment(
            &upload("assets/skills/foo/last.txt"),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap();
    let refused = engine
        .upload_attachment(
            &upload("assets/skills/foo/over.txt"),
            &Scope::Unrestricted,
            None,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("512 files"), "{refused}");
}

/// A delete of a skill whose files lie in its exact folder and in another
/// spelling removes the exact folder's files and names each of the other
/// spelling's files in `skill_files_left`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delete_names_the_other_spelling_as_left() {
    let (_tmp, engine) = build(&[], ENG_AND_OPS, true).await;
    virtual_skill(
        &engine,
        "foo",
        &["assets/skills/foo/run.sh", "assets/skills/Foo/run.sh"],
    )
    .await;
    let receipt = engine
        .delete_engram(&crystalline_service::params::DeleteParams {
            identifier: "agent-skills/foo".to_string(),
            domain: "notes".to_string(),
            expected_checksum: None,
        })
        .await
        .unwrap();
    let left: Vec<&str> = receipt["skill_files_left"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["path"].as_str())
        .collect();
    assert_eq!(left, ["assets/skills/Foo/run.sh"], "{receipt}");
    let deleted: Vec<&str> = receipt["skill_files_deleted"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["path"].as_str())
        .collect();
    assert_eq!(deleted, ["assets/skills/foo/run.sh"], "{receipt}");
}

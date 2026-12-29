//! Engine-level tests for `Engine::provision`: allow persists the decision
//! into the config file this engine owns and returns a report, and a
//! read-only instance refuses allow but still answers status. Most tests
//! exercise the engine method directly, one layer below the ctl `provision`
//! command that just forwards to it and serializes the same report
//! `Engine::provision` already returns; the `skill_sightings` command is
//! also asked through `control::answer_for_test`, the seam the socket's
//! verbs are driven through.
//!
//! Unix only: `install_receipt_path`/`receipt_path`/a harness's artifact
//! base all resolve from `HOME`/`XDG_STATE_HOME`, so every test here
//! redirects them to a scratch directory, the same shared-lock,
//! preserve-and-restore technique `crates/core/tests/it/orchestrate.rs` uses
//! for the same reason.
#![cfg(unix)]

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;

use crystalline_core::config::{DomainEntry, GlobalConfig, Provision};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::engine::ProvisionAction;
use crystalline_service::rest::{AuthStore, Role};
use crystalline_service::{DomainAccess, Engine, EngineError, EnvOverlay, Scope};
use tokio::sync::Mutex as TokioMutex;

/// Serializes every `HOME`/`XDG_STATE_HOME`-mutating test in this binary. A
/// tokio mutex, not `std::sync::Mutex`: every test holds the guard across an
/// `.await`, which clippy's `await_holding_lock` flags for a std lock.
static HOME_LOCK: TokioMutex<()> = TokioMutex::const_new(());

fn set_env(home: &Path, xdg_state_home: &Path) -> (Option<OsString>, Option<OsString>) {
    let previous = (std::env::var_os("HOME"), std::env::var_os("XDG_STATE_HOME"));
    // SAFETY: guarded by HOME_LOCK; restored via restore_env before the test
    // returns.
    unsafe {
        std::env::set_var("HOME", home);
        std::env::set_var("XDG_STATE_HOME", xdg_state_home);
    }
    previous
}

fn restore_env(previous: (Option<OsString>, Option<OsString>)) {
    match previous.0 {
        Some(v) => unsafe { std::env::set_var("HOME", v) },
        None => unsafe { std::env::remove_var("HOME") },
    }
    match previous.1 {
        Some(v) => unsafe { std::env::set_var("XDG_STATE_HOME", v) },
        None => unsafe { std::env::remove_var("XDG_STATE_HOME") },
    }
}

// --- fixture helpers ---------------------------------------------------------

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// A harbor-shaped MANIFEST declaring skills, commands and agents (no mcps -
/// this engine-level suite never wants a real harness CLI on `PATH`, which
/// `crates/cli/tests/setup/provision.rs` already covers with a shim).
fn write_harbor(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: harbor\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n\
         # harbor\n\n\
         ## Scope\n\n- Coastal navigation knowledge\n\n\
         ## When to Use\n\n- When docking\n\n\
         ## Provisioning\n\n- skills: skills\n- commands: commands\n- agents: agents\n",
    )
    .unwrap();
    write(
        dir,
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\n---\n\nReads the harbor's tide tables.\n",
    );
    write(
        dir,
        "commands/charts/plot-route.md",
        "Plot a route between two buoys.\n",
    );
    write(
        dir,
        "agents/quartermaster.md",
        "# Quartermaster\n\nKeeps the manifest of stores.\n",
    );
}

/// Mark claude-code onboarded in the install receipt this test's isolated
/// `XDG_STATE_HOME` resolves to, so `Engine::provision` finds a harness to
/// reconcile into.
fn write_install_receipt(xdg_state_home: &Path) {
    let path = xdg_state_home.join("crystalline").join("installs.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&serde_json::json!({
            "format": 1,
            "installs": [
                {
                    "harness": "claude-code",
                    "scope": "user",
                    "version": "0.0.0",
                    "parts": { "mcp": true, "hooks": true, "skills": true },
                    "skills": []
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
}

/// A single-domain config: harbor, rooted at `harbor_dir`, undecided.
fn config_with_harbor(harbor_dir: &Path) -> GlobalConfig {
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("harbor".to_string(), DomainEntry::file(harbor_dir));
    cfg
}

async fn engine_at(config_path: &Path, config: GlobalConfig, read_only: bool) -> Engine {
    let store = TursoStore::open_in_memory().await.unwrap();
    Engine::new(
        Arc::new(StoreLock::new(store)),
        config,
        None,
        Some(config_path.to_path_buf()),
    )
    .with_read_only(read_only)
}

// --- tests ---------------------------------------------------------------

#[tokio::test]
async fn allow_persists_the_decision_into_the_config_file_and_returns_a_report() {
    let _guard = HOME_LOCK.lock().await;
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let previous = set_env(&home, &xdg_state_home);

    let harbor_dir = work.path().join("kb-harbor");
    write_harbor(&harbor_dir);
    write_install_receipt(&xdg_state_home);

    let config_path = work.path().join("config.yaml");
    let engine = engine_at(&config_path, config_with_harbor(&harbor_dir), false).await;

    let data = engine
        .provision(
            &ProvisionAction::Allow {
                domain: "harbor".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();

    // The decision landed on the config file this engine owns, byte for
    // byte readable back off disk - not just the in-memory config.
    let saved: GlobalConfig = crystalline_core::config::load_yaml(&config_path).unwrap();
    assert_eq!(
        saved.domains["harbor"].provision,
        Some(crystalline_core::config::Provision::all())
    );

    // A report comes back naming the one harness this machine onboarded and
    // what it did.
    let harnesses = data["harnesses"].as_array().unwrap();
    assert_eq!(harnesses.len(), 1, "{data}");
    assert_eq!(harnesses[0]["harness"], "claude-code");
    let actions = harnesses[0]["actions"].as_array().unwrap();
    assert!(actions.iter().any(|a| a["status"] == "installed"), "{data}");
    assert!(
        data["pending"].as_array().unwrap().is_empty(),
        "harbor is decided, not pending: {data}"
    );

    // The files actually landed under the isolated HOME.
    assert!(home.join(".claude/skills/tide-tables/SKILL.md").exists());
    assert!(home.join(".claude/commands/charts/plot-route.md").exists());
    assert!(home.join(".claude/agents/quartermaster.md").exists());

    restore_env(previous);
}

#[tokio::test]
async fn read_only_refuses_allow_but_answers_status() {
    let _guard = HOME_LOCK.lock().await;
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let previous = set_env(&home, &xdg_state_home);

    let harbor_dir = work.path().join("kb-harbor");
    write_harbor(&harbor_dir);
    write_install_receipt(&xdg_state_home);

    let config_path = work.path().join("config.yaml");
    let engine = engine_at(&config_path, config_with_harbor(&harbor_dir), true).await;

    let err = engine
        .provision(
            &ProvisionAction::Allow {
                domain: "harbor".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::ReadOnly), "{err}");
    // Nothing was ever written: a read-only refusal happens before any file
    // touches disk.
    assert!(!config_path.exists());
    assert!(!home.join(".claude").exists());

    let err = engine
        .provision(&ProvisionAction::Apply, &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::ReadOnly), "{err}");

    // status is still answered on a read-only instance, the same "Show is
    // always allowed" carve-out `configure` documents.
    let data = engine
        .provision(&ProvisionAction::Status, &Scope::Unrestricted)
        .await
        .unwrap();
    let domains = data["domains"].as_array().unwrap();
    assert_eq!(domains.len(), 1, "{data}");
    assert_eq!(domains[0]["domain"], "harbor");
    assert_eq!(domains[0]["decision"], "undecided");
    let pending = data["pending"].as_array().unwrap();
    assert_eq!(pending[0]["domain"], "harbor", "{data}");

    restore_env(previous);
}

#[tokio::test]
async fn allow_on_an_unknown_or_virtual_domain_errors_through_the_normal_mapping() {
    let _guard = HOME_LOCK.lock().await;
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let previous = set_env(&home, &xdg_state_home);

    let harbor_dir = work.path().join("kb-harbor");
    write_harbor(&harbor_dir);
    write_install_receipt(&xdg_state_home);

    let mut cfg = config_with_harbor(&harbor_dir);
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());

    let config_path = work.path().join("config.yaml");
    let engine = engine_at(&config_path, cfg, false).await;

    let err = engine
        .provision(
            &ProvisionAction::Allow {
                domain: "does-not-exist".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::UnknownDomain { .. }), "{err}");
    let message = err.to_string();
    assert!(message.contains("does-not-exist"), "{message}");
    assert!(message.contains("harbor"), "{message}");

    let err = engine
        .provision(
            &ProvisionAction::Deny {
                domain: "notes".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Invalid(_)), "{err}");
    assert!(err.to_string().contains("virtual"), "{err}");

    // Neither failed decision touched the config file.
    assert!(!config_path.exists());

    restore_env(previous);
}

#[tokio::test]
async fn env_defined_domain_decisions_are_refused_naming_the_variable() {
    let _guard = HOME_LOCK.lock().await;
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let previous = set_env(&home, &xdg_state_home);

    let harbor_dir = work.path().join("kb-harbor");
    write_harbor(&harbor_dir);
    write_install_receipt(&xdg_state_home);

    // Harbor is both in the config (shadowed) and defined by the
    // environment; cove is env-only. The overlay is injected the seam-safe
    // way, never through the process environment.
    let overlay = EnvOverlay::from_vars(vec![
        (
            "CRYSTALLINE_DOMAIN_HARBOR".to_string(),
            harbor_dir.display().to_string(),
        ),
        (
            "CRYSTALLINE_DOMAIN_COVE".to_string(),
            work.path().join("kb-cove").display().to_string(),
        ),
    ])
    .unwrap();
    let config_path = work.path().join("config.yaml");
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Engine::new(
        Arc::new(StoreLock::new(store)),
        config_with_harbor(&harbor_dir),
        None,
        Some(config_path.clone()),
    )
    .with_env_overlay(overlay);

    // Shadowed: the variable is the domain's source of truth, so a decision
    // written to the file would be silently discarded on the next overlay
    // apply - refused up front, naming the variable.
    let err = engine
        .provision(
            &ProvisionAction::Allow {
                domain: "harbor".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Conflict(_)), "{err}");
    assert!(
        err.to_string().contains("CRYSTALLINE_DOMAIN_HARBOR"),
        "{err}"
    );

    // Env-only: the env message too, never UnknownDomain - status lists the
    // domain, so "not registered" would be a lie.
    let err = engine
        .provision(
            &ProvisionAction::Deny {
                domain: "cove".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Conflict(_)), "{err}");
    assert!(err.to_string().contains("CRYSTALLINE_DOMAIN_COVE"), "{err}");

    // Neither refused decision touched the config file.
    assert!(!config_path.exists());

    restore_env(previous);
}

/// **The reconcile runs over the machine; the report goes to one caller.**
///
/// `provision` with `action: "apply"` names no domain, so nothing refuses it
/// up front and every caller reaches it - an authenticated stranger, and on an
/// instance with `auth.mcp` off every anonymous agent. What comes back is not
/// only a list of actions: `notices` is free prose raised while reconciling,
/// and several of those notices name the domain they are about. A private
/// domain that ships something a harness has no surface for, or that is
/// virtual, or that collides with another domain, would announce itself there
/// to anybody who asked - through the one arm of `provision` that takes no
/// argument to gate.
///
/// The virtual-domain skip is the cheapest of those notices to raise and needs
/// no harness at all, so it is the one this pins. `shed` is the control: it
/// raises the same notice, it is not private, and it has to survive.
#[tokio::test]
async fn an_apply_report_names_no_domain_the_caller_may_not_see() {
    let _guard = HOME_LOCK.lock().await;
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let previous = set_env(&home, &xdg_state_home);

    // No install receipt is written, so this machine has no harness onboarded:
    // `apply` raises its notices and stops without touching a single file.
    let harbor_dir = work.path().join("kb-harbor");
    write_harbor(&harbor_dir);
    let mut cfg = config_with_harbor(&harbor_dir);
    for name in ["shed", "vault"] {
        cfg.domains.insert(
            name.to_string(),
            DomainEntry {
                provision: Some(crystalline_core::config::Provision::all()),
                ..DomainEntry::virtual_domain()
            },
        );
    }

    let config_path = work.path().join("config.yaml");
    let engine = engine_at(&config_path, cfg, false).await;

    let auth = Arc::new(
        AuthStore::open(&work.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("keeper", "keeper", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    auth.set_domain_visibility("vault", true, "keeper")
        .await
        .unwrap();
    engine.set_domain_access(Arc::new(DomainAccess::new(auth)));

    // Guard against a vacuous pass: the assertions below say nothing unless
    // this caller really does have `vault` hidden from it.
    assert_eq!(
        engine.hidden_domains(&Scope::Anonymous).await.unwrap(),
        Some(std::collections::HashSet::from(["vault".to_string()])),
    );

    let theirs = engine
        .provision(&ProvisionAction::Apply, &Scope::Anonymous)
        .await
        .unwrap();
    let notices = theirs["notices"].to_string();
    assert!(
        notices.contains("`shed`"),
        "the report is a real one, with the notice a visible domain raises:\n{notices}"
    );
    assert!(
        !notices.contains("vault"),
        "and no notice about the domain this caller may not see:\n{notices}"
    );
    assert!(
        !theirs.to_string().contains("vault"),
        "nor anywhere else in the report:\n{theirs}"
    );
    assert_eq!(
        theirs["pending"][0]["domain"], "harbor",
        "the rest of the report is untouched:\n{theirs}"
    );

    // The machine owner sees both, which is what says the filter is about the
    // caller rather than about the notice.
    let mine = engine
        .provision(&ProvisionAction::Apply, &Scope::Unrestricted)
        .await
        .unwrap();
    let notices = mine["notices"].to_string();
    assert!(
        notices.contains("`shed`") && notices.contains("`vault`"),
        "the machine owner is told about both:\n{notices}"
    );

    restore_env(previous);
}

/// **A decision about a name nobody registered lists only the domains the
/// caller may see.** The open tier (`auth.mcp` off) lets an anonymous agent
/// reach `allow` and `deny`, and the refusal for an unknown name used to list
/// every registered file domain, private ones included. That turned a typo
/// into a way to read the names of domains this caller is not shown anywhere
/// else. `harbor` is the control: it is visible and has to stay in the list.
#[tokio::test]
async fn an_unknown_domain_refusal_names_no_domain_the_caller_may_not_see() {
    let _guard = HOME_LOCK.lock().await;
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let previous = set_env(&home, &xdg_state_home);

    let harbor_dir = work.path().join("kb-harbor");
    write_harbor(&harbor_dir);
    let vault_dir = work.path().join("kb-vault");
    std::fs::create_dir_all(&vault_dir).unwrap();
    let mut cfg = config_with_harbor(&harbor_dir);
    cfg.domains
        .insert("vault".to_string(), DomainEntry::file(&vault_dir));

    let config_path = work.path().join("config.yaml");
    let engine = engine_at(&config_path, cfg, false).await;

    let auth = Arc::new(
        AuthStore::open(&work.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("keeper", "keeper", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    auth.set_domain_visibility("vault", true, "keeper")
        .await
        .unwrap();
    engine.set_domain_access(Arc::new(DomainAccess::new(auth)));

    // Guard against a vacuous pass: this caller really has `vault` hidden.
    assert_eq!(
        engine.hidden_domains(&Scope::Anonymous).await.unwrap(),
        Some(std::collections::HashSet::from(["vault".to_string()])),
    );

    for action in [
        ProvisionAction::Allow {
            domain: "does-not-exist".to_string(),
        },
        ProvisionAction::Deny {
            domain: "does-not-exist".to_string(),
        },
    ] {
        let err = engine
            .provision(&action, &Scope::Anonymous)
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::UnknownDomain { .. }), "{err}");
        let message = err.to_string();
        assert!(message.contains("does-not-exist"), "{message}");
        assert!(message.contains("harbor"), "{message}");
        assert!(
            !message.contains("vault"),
            "the refusal must not name a domain this caller may not see: {message}"
        );
    }

    // Naming the hidden domain itself is refused in the same words, without a
    // decision being recorded: the engine does not lean on the MCP gate alone.
    let err = engine
        .provision(
            &ProvisionAction::Allow {
                domain: "vault".to_string(),
            },
            &Scope::Anonymous,
        )
        .await
        .unwrap_err();
    match &err {
        EngineError::UnknownDomain { registered, .. } => {
            assert_eq!(registered, &vec!["harbor".to_string()], "{err}")
        }
        other => panic!("expected an unknown-domain refusal, got {other}"),
    }

    // The machine owner still gets the whole list.
    let message = engine
        .provision(
            &ProvisionAction::Allow {
                domain: "does-not-exist".to_string(),
            },
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("harbor") && message.contains("vault"),
        "{message}"
    );

    assert!(!config_path.exists());
    restore_env(previous);
}

/// **A private domain defined by the environment is refused like an unknown
/// name, before the environment check can name it or its variable.** The two
/// refusals also come from one helper, so a hidden name and a typo read back
/// the same visible set, env domains included.
#[tokio::test]
async fn a_hidden_env_domain_is_refused_like_an_unknown_name() {
    let _guard = HOME_LOCK.lock().await;
    let work = tempfile::tempdir().unwrap();
    let home = work.path().join("home");
    let xdg_state_home = work.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_state_home).unwrap();
    let previous = set_env(&home, &xdg_state_home);

    let harbor_dir = work.path().join("kb-harbor");
    write_harbor(&harbor_dir);
    let overlay = EnvOverlay::from_vars(vec![
        (
            "CRYSTALLINE_DOMAIN_COVE".to_string(),
            work.path().join("kb-cove").display().to_string(),
        ),
        (
            "CRYSTALLINE_DOMAIN_REEF".to_string(),
            work.path().join("kb-reef").display().to_string(),
        ),
    ])
    .unwrap();
    let config_path = work.path().join("config.yaml");
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Engine::new(
        Arc::new(StoreLock::new(store)),
        config_with_harbor(&harbor_dir),
        None,
        Some(config_path.clone()),
    )
    .with_env_overlay(overlay);

    let auth = Arc::new(
        AuthStore::open(&work.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("keeper", "keeper", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    auth.set_domain_visibility("cove", true, "keeper")
        .await
        .unwrap();
    engine.set_domain_access(Arc::new(DomainAccess::new(auth)));
    assert_eq!(
        engine.hidden_domains(&Scope::Anonymous).await.unwrap(),
        Some(std::collections::HashSet::from(["cove".to_string()])),
    );

    let decide = |name: &str| ProvisionAction::Allow {
        domain: name.to_string(),
    };
    let hidden = engine
        .provision(&decide("cove"), &Scope::Anonymous)
        .await
        .unwrap_err();
    assert!(
        matches!(hidden, EngineError::UnknownDomain { .. }),
        "a hidden env domain is refused as unknown, not with the env message: {hidden}"
    );
    let unknown = engine
        .provision(&decide("typo"), &Scope::Anonymous)
        .await
        .unwrap_err();
    let hidden = hidden.to_string();
    let unknown = unknown.to_string();
    assert!(
        !hidden.contains("CRYSTALLINE_DOMAIN_COVE") && !unknown.contains("cove"),
        "{hidden}\n{unknown}"
    );
    assert!(
        unknown.contains("reef"),
        "the visible env domain is listed: {unknown}"
    );
    assert_eq!(
        hidden.replace("'cove'", "'NAME'"),
        unknown.replace("'typo'", "'NAME'"),
        "a hidden name and a typo read back the same bytes"
    );

    assert!(!config_path.exists());
    restore_env(previous);
}

// --- take and skip -------------------------------------------------------

/// A scratch `HOME` and `XDG_STATE_HOME` under one temp directory, with
/// claude-code onboarded and harbor (plus an optional skill) written at
/// `kb-harbor`. The caller holds [`HOME_LOCK`] and calls
/// [`Sandbox::finish`] before it returns.
struct Sandbox {
    work: tempfile::TempDir,
    home: std::path::PathBuf,
    harbor_dir: std::path::PathBuf,
    config_path: std::path::PathBuf,
    previous: (Option<OsString>, Option<OsString>),
}

impl Sandbox {
    fn new() -> Sandbox {
        let work = tempfile::tempdir().unwrap();
        let home = work.path().join("home");
        let xdg_state_home = work.path().join("state");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&xdg_state_home).unwrap();
        let previous = set_env(&home, &xdg_state_home);
        let harbor_dir = work.path().join("kb-harbor");
        write_harbor(&harbor_dir);
        write_optional_skill(&harbor_dir);
        write_install_receipt(&xdg_state_home);
        let config_path = work.path().join("config.yaml");
        Sandbox {
            work,
            home,
            harbor_dir,
            config_path,
            previous,
        }
    }

    fn installed(&self, rel: &str) -> bool {
        self.home.join(".claude").join(rel).exists()
    }

    fn saved_decision(&self) -> Option<Provision> {
        let saved: GlobalConfig = crystalline_core::config::load_yaml(&self.config_path).unwrap();
        saved.domains["harbor"].provision.clone()
    }

    fn finish(self) {
        restore_env(self.previous);
    }
}

/// A second harbor skill the author marked optional.
fn write_optional_skill(dir: &Path) {
    write(
        dir,
        "skills/storm-charts/SKILL.md",
        "---\nname: storm-charts\nmetadata:\n  provision: optional\n---\n\nReads storm charts.\n",
    );
}

fn take(domain: &str, names: &[&str]) -> ProvisionAction {
    ProvisionAction::Take {
        domain: domain.to_string(),
        artifacts: strings(names),
    }
}

fn skip(domain: &str, names: &[&str]) -> ProvisionAction {
    ProvisionAction::Skip {
        domain: domain.to_string(),
        artifacts: strings(names),
    }
}

fn allow(domain: &str) -> ProvisionAction {
    ProvisionAction::Allow {
        domain: domain.to_string(),
    }
}

fn deny(domain: &str) -> ProvisionAction {
    ProvisionAction::Deny {
        domain: domain.to_string(),
    }
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// The text of every notice in a report.
fn notices(report: &serde_json::Value) -> Vec<String> {
    report["notices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect()
}

/// Whether a report carries the notice that older versions cannot read the
/// decision.
fn has_older_versions_notice(report: &serde_json::Value) -> bool {
    notices(report)
        .iter()
        .any(|n| n.starts_with("Older Crystalline versions cannot read"))
}

#[tokio::test]
async fn skip_persists_an_except_list_and_reconciles() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        false,
    )
    .await;

    let data = engine
        .provision(
            &skip("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();

    // Skip on a domain with no decision yet installs everything else.
    assert_eq!(
        sandbox.saved_decision(),
        Some(Provision::All {
            except: strings(&["skills/tide-tables"]),
            also: Vec::new(),
        })
    );
    assert_eq!(
        data["decided"],
        serde_json::json!({
            "domain": "harbor",
            "decision": "allowed",
            "selection": { "except": ["skills/tide-tables"], "also": [] },
        }),
        "{data}"
    );
    assert!(!sandbox.installed("skills/tide-tables"), "{data}");
    assert!(sandbox.installed("commands/charts/plot-route.md"));
    assert!(sandbox.installed("agents/quartermaster.md"));
    // The optional skill was not taken, so it stays out.
    assert!(!sandbox.installed("skills/storm-charts"));
    sandbox.finish();
}

#[tokio::test]
async fn take_on_an_undecided_domain_persists_only_and_reconciles() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        false,
    )
    .await;

    let data = engine
        .provision(
            &take(
                "harbor",
                &["commands/charts/plot-route", "skills/storm-charts"],
            ),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();

    assert_eq!(
        sandbox.saved_decision(),
        Some(Provision::Only(strings(&[
            "commands/charts/plot-route",
            "skills/storm-charts"
        ])))
    );
    assert_eq!(
        data["decided"],
        serde_json::json!({
            "domain": "harbor",
            "decision": "only",
            "selection": { "only": ["commands/charts/plot-route", "skills/storm-charts"] },
        }),
        "{data}"
    );
    assert!(sandbox.installed("commands/charts/plot-route.md"), "{data}");
    assert!(sandbox.installed("skills/storm-charts/SKILL.md"), "{data}");
    assert!(!sandbox.installed("skills/tide-tables"));
    assert!(!sandbox.installed("agents/quartermaster.md"));
    sandbox.finish();
}

#[tokio::test]
async fn allow_after_a_pick_writes_plain_true() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        false,
    )
    .await;

    engine
        .provision(
            &skip("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(!sandbox.installed("skills/tide-tables"));

    let data = engine
        .provision(&allow("harbor"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(sandbox.saved_decision(), Some(Provision::all()));
    let yaml = std::fs::read_to_string(&sandbox.config_path).unwrap();
    assert!(yaml.contains("provision: true"), "{yaml}");
    assert_eq!(
        data["decided"],
        serde_json::json!({ "domain": "harbor", "decision": "allowed", "selection": null }),
        "{data}"
    );
    assert!(!has_older_versions_notice(&data), "{data}");
    assert!(sandbox.installed("skills/tide-tables/SKILL.md"));
    sandbox.finish();
}

/// `allow` clears `except` and `only` but keeps the optional artifacts that
/// were taken, so a pick never silently retires one.
#[tokio::test]
async fn allow_after_a_pick_keeps_taken_optional_artifacts() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        false,
    )
    .await;

    // `{except: [skills/tide-tables], also: [skills/storm-charts]}`.
    engine
        .provision(
            &skip("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    engine
        .provision(
            &take("harbor", &["skills/storm-charts"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        sandbox.saved_decision(),
        Some(Provision::All {
            except: strings(&["skills/tide-tables"]),
            also: strings(&["skills/storm-charts"]),
        })
    );
    assert!(sandbox.installed("skills/storm-charts/SKILL.md"));

    let data = engine
        .provision(&allow("harbor"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(
        sandbox.saved_decision(),
        Some(Provision::All {
            except: Vec::new(),
            also: strings(&["skills/storm-charts"]),
        })
    );
    assert_eq!(
        data["decided"]["selection"],
        serde_json::json!({ "except": [], "also": ["skills/storm-charts"] }),
        "{data}"
    );
    assert!(has_older_versions_notice(&data), "{data}");
    assert!(sandbox.installed("skills/storm-charts/SKILL.md"), "{data}");
    assert!(sandbox.installed("skills/tide-tables/SKILL.md"), "{data}");

    // From `only`, allow keeps the taken names that are optional.
    engine
        .provision(&deny("harbor"), &Scope::Unrestricted)
        .await
        .unwrap();
    engine
        .provision(
            &take("harbor", &["agents/quartermaster", "skills/storm-charts"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    engine
        .provision(&allow("harbor"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(
        sandbox.saved_decision(),
        Some(Provision::All {
            except: Vec::new(),
            also: strings(&["skills/storm-charts"]),
        })
    );
    assert!(sandbox.installed("skills/storm-charts/SKILL.md"));
    assert!(sandbox.installed("commands/charts/plot-route.md"));

    // With no optional artifact taken, allow writes plain `true`.
    engine
        .provision(
            &skip("harbor", &["skills/storm-charts"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let data = engine
        .provision(&allow("harbor"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(sandbox.saved_decision(), Some(Provision::all()));
    assert!(!has_older_versions_notice(&data), "{data}");
    assert!(!sandbox.installed("skills/storm-charts"));
    sandbox.finish();
}

#[tokio::test]
async fn skip_with_an_unknown_name_refuses_and_writes_nothing() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        false,
    )
    .await;

    // One unknown name refuses the whole call, the good name included.
    let err = engine
        .provision(
            &skip("harbor", &["skills/tide-tables", "skills/fog-horns"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Invalid(_)), "{err}");
    let message = err.to_string();
    assert!(
        message.contains("does not ship `skills/fog-horns`"),
        "{message}"
    );
    assert!(message.contains("`skills/tide-tables`"), "{message}");

    // A malformed name is refused too.
    let err = engine
        .provision(&take("harbor", &["skills"]), &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Invalid(_)), "{err}");
    assert!(err.to_string().contains("is not an artifact name"), "{err}");

    assert!(!sandbox.config_path.exists());
    assert!(!sandbox.home.join(".claude").exists());
    sandbox.finish();
}

#[tokio::test]
async fn read_only_refuses_take_and_skip_but_answers_status() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        true,
    )
    .await;

    for action in [
        take("harbor", &["skills/tide-tables"]),
        skip("harbor", &["skills/tide-tables"]),
    ] {
        let err = engine
            .provision(&action, &Scope::Unrestricted)
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::ReadOnly), "{err}");
    }
    assert!(!sandbox.config_path.exists());
    assert!(!sandbox.home.join(".claude").exists());

    let data = engine
        .provision(&ProvisionAction::Status, &Scope::Unrestricted)
        .await
        .unwrap();
    let harbor = &data["domains"][0];
    assert_eq!(harbor["decision"], "undecided", "{data}");
    assert_eq!(harbor["selection"], serde_json::Value::Null, "{data}");
    let artifacts = harbor["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 4, "{data}");
    assert!(artifacts.iter().all(|a| a["on"] == false), "{data}");
    sandbox.finish();
}

#[tokio::test]
async fn take_and_skip_on_an_env_defined_or_virtual_domain_are_refused() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let overlay = EnvOverlay::from_vars(vec![
        (
            "CRYSTALLINE_DOMAIN_HARBOR".to_string(),
            sandbox.harbor_dir.display().to_string(),
        ),
        (
            "CRYSTALLINE_DOMAIN_COVE".to_string(),
            sandbox.work.path().join("kb-cove").display().to_string(),
        ),
    ])
    .unwrap();
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Engine::new(
        Arc::new(StoreLock::new(store)),
        cfg,
        None,
        Some(sandbox.config_path.clone()),
    )
    .with_env_overlay(overlay);

    for domain in ["harbor", "cove", "notes"] {
        let allowed = engine
            .provision(&allow(domain), &Scope::Unrestricted)
            .await
            .unwrap_err()
            .to_string();
        for action in [
            take(domain, &["skills/tide-tables"]),
            skip(domain, &["skills/tide-tables"]),
        ] {
            let err = engine
                .provision(&action, &Scope::Unrestricted)
                .await
                .unwrap_err()
                .to_string();
            assert_eq!(err, allowed, "{domain}: the same refusal as allow");
        }
        let expected = match domain {
            "harbor" => "CRYSTALLINE_DOMAIN_HARBOR",
            "cove" => "CRYSTALLINE_DOMAIN_COVE",
            _ => "virtual",
        };
        assert!(allowed.contains(expected), "{allowed}");
    }

    assert!(!sandbox.config_path.exists());
    sandbox.finish();
}

/// A private domain is refused like a name nobody registered, before its
/// listing is read, so the refusal never says what the domain ships.
#[tokio::test]
async fn a_hidden_domain_take_is_refused_like_an_unknown_name() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let vault_dir = sandbox.work.path().join("kb-vault");
    write_harbor(&vault_dir);
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains
        .insert("vault".to_string(), DomainEntry::file(&vault_dir));
    let engine = engine_at(&sandbox.config_path, cfg, false).await;

    let auth = Arc::new(
        AuthStore::open(&sandbox.work.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("keeper", "keeper", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    auth.set_domain_visibility("vault", true, "keeper")
        .await
        .unwrap();
    engine.set_domain_access(Arc::new(DomainAccess::new(auth)));
    assert_eq!(
        engine.hidden_domains(&Scope::Anonymous).await.unwrap(),
        Some(std::collections::HashSet::from(["vault".to_string()])),
    );

    // A name the hidden domain does not ship: were the domain listed, the
    // refusal would name what it ships.
    let actions: [fn(&str) -> ProvisionAction; 2] = [
        |d| take(d, &["skills/fog-horns"]),
        |d| skip(d, &["skills/fog-horns"]),
    ];
    for action in actions {
        let hidden = engine
            .provision(&action("vault"), &Scope::Anonymous)
            .await
            .unwrap_err();
        assert!(
            matches!(hidden, EngineError::UnknownDomain { .. }),
            "{hidden}"
        );
        let unknown = engine
            .provision(&action("typo"), &Scope::Anonymous)
            .await
            .unwrap_err();
        let hidden = hidden.to_string();
        assert!(!hidden.contains("tide-tables"), "{hidden}");
        assert_eq!(
            hidden.replace("'vault'", "'NAME'"),
            unknown.to_string().replace("'typo'", "'NAME'"),
            "a hidden name and a typo read back the same bytes"
        );
    }

    assert!(!sandbox.config_path.exists());
    sandbox.finish();
}

#[tokio::test]
async fn status_json_carries_selection_artifacts_stale_and_malformed() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains.get_mut("harbor").unwrap().provision = Some(Provision::All {
        except: strings(&["skills", "skills/old-charts", "skills/tide-tables"]),
        also: strings(&["skills/storm-charts"]),
    });
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    let engine = engine_at(&sandbox.config_path, cfg, false).await;

    let data = engine
        .provision(&ProvisionAction::Status, &Scope::Unrestricted)
        .await
        .unwrap();
    let domains = data["domains"].as_array().unwrap();
    let harbor = domains.iter().find(|d| d["domain"] == "harbor").unwrap();
    assert_eq!(harbor["decision"], "allowed", "{data}");
    assert_eq!(
        harbor["selection"],
        serde_json::json!({
            "except": ["skills", "skills/old-charts", "skills/tide-tables"],
            "also": ["skills/storm-charts"],
        }),
        "{data}"
    );
    let row = |key: &str| {
        harbor["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["key"] == key)
            .cloned()
            .unwrap_or_else(|| panic!("no row for {key}: {data}"))
    };
    assert_eq!(
        row("skills/storm-charts"),
        serde_json::json!({
            "key": "skills/storm-charts",
            "kind": "skills",
            "name": "storm-charts",
            "optional": true,
            "on": true,
        })
    );
    assert_eq!(row("skills/tide-tables")["on"], false);
    assert_eq!(row("skills/tide-tables")["optional"], false);
    assert_eq!(
        row("commands/charts/plot-route")["name"],
        "charts/plot-route"
    );
    assert_eq!(row("commands/charts/plot-route")["kind"], "commands");
    assert_eq!(row("agents/quartermaster")["on"], true);
    assert_eq!(harbor["artifacts"].as_array().unwrap().len(), 4, "{data}");
    assert_eq!(harbor["stale"], serde_json::json!(["skills/old-charts"]));
    assert_eq!(harbor["malformed"], serde_json::json!(["skills"]));
    // The keys that were there before are unchanged.
    assert_eq!(harbor["declares"], true);
    assert_eq!(harbor["parse_problems"], 0);
    assert_eq!(harbor["counts"]["skills"], 2, "{data}");

    // A virtual domain keeps empty lists and no selection.
    let notes = domains.iter().find(|d| d["domain"] == "notes").unwrap();
    assert_eq!(notes["selection"], serde_json::Value::Null);
    assert_eq!(notes["artifacts"], serde_json::json!([]));
    assert_eq!(notes["stale"], serde_json::json!([]));
    assert_eq!(notes["malformed"], serde_json::json!([]));
    sandbox.finish();
}

#[tokio::test]
async fn skip_and_take_add_the_older_versions_notice_only_for_a_map() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        false,
    )
    .await;

    // A map: one notice, naming the domain between backticks so the
    // hidden-domain filter can find it.
    let data = engine
        .provision(
            &skip("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let older: Vec<String> = notices(&data)
        .into_iter()
        .filter(|n| n.starts_with("Older Crystalline versions"))
        .collect();
    assert_eq!(older.len(), 1, "{data}");
    assert!(older[0].contains("`harbor`"), "{}", older[0]);
    assert!(older[0].contains("`config.yaml`"), "{}", older[0]);

    // Taking the name back normalizes to plain `true`: no notice.
    let data = engine
        .provision(
            &take("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(sandbox.saved_decision(), Some(Provision::all()));
    assert!(!has_older_versions_notice(&data), "{data}");

    // A name that changes nothing gets a note naming the domain.
    let data = engine
        .provision(
            &take("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(
        notices(&data).contains(&"`skills/tide-tables` is already on in `harbor`.".to_string()),
        "{data}"
    );
    assert!(!has_older_versions_notice(&data), "{data}");

    // Deny then take: `only` is a map again.
    engine
        .provision(&deny("harbor"), &Scope::Unrestricted)
        .await
        .unwrap();
    let data = engine
        .provision(
            &take("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert!(has_older_versions_notice(&data), "{data}");

    // Skipping the last name of `only` normalizes to plain `false`.
    let data = engine
        .provision(
            &skip("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(sandbox.saved_decision(), Some(Provision::Deny));
    assert!(!has_older_versions_notice(&data), "{data}");
    assert_eq!(data["decided"]["decision"], "denied", "{data}");
    sandbox.finish();
}

/// The daemon path and the static fallback write a pick through one seam,
/// so the same steps on the same config give the same bytes on disk.
#[tokio::test]
async fn the_daemon_and_the_fallback_write_the_same_pick() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let daemon_path = sandbox.config_path.clone();
    let fallback_path = sandbox.work.path().join("fallback.yaml");
    let cfg = config_with_harbor(&sandbox.harbor_dir);
    crystalline_core::config::save_yaml(&daemon_path, &cfg).unwrap();
    crystalline_core::config::save_yaml(&fallback_path, &cfg).unwrap();
    let engine = engine_at(&daemon_path, cfg, false).await;

    let steps: [(&str, &[&str]); 3] = [
        ("skip", &["skills/tide-tables"]),
        ("take", &["skills/storm-charts"]),
        ("skip", &["agents/quartermaster"]),
    ];
    for (action, names) in steps {
        let engine_action = if action == "skip" {
            skip("harbor", names)
        } else {
            take("harbor", names)
        };
        let daemon = engine
            .provision(&engine_action, &Scope::Unrestricted)
            .await
            .unwrap();
        let fallback = crystalline_service::client::provision(
            action,
            Some("harbor"),
            &strings(names),
            Some(&fallback_path),
        )
        .await
        .unwrap();
        assert_eq!(daemon["decided"], fallback["decided"], "{action} {names:?}");
        assert_eq!(
            has_older_versions_notice(&daemon),
            has_older_versions_notice(&fallback)
        );
        let daemon_yaml = std::fs::read(&daemon_path).unwrap();
        let fallback_yaml = std::fs::read(&fallback_path).unwrap();
        assert_eq!(daemon_yaml, fallback_yaml, "after {action} {names:?}");
    }
    let yaml = std::fs::read_to_string(&daemon_path).unwrap();
    assert!(yaml.contains("except:"), "{yaml}");
    assert!(yaml.contains("also:"), "{yaml}");
    sandbox.finish();
}

// --- the skills a decision serves --------------------------------------------

/// A sink that counts the `notifications/resources/list_changed` it is sent.
/// This binary has no `support` module, so it keeps its own.
#[derive(Debug, Default)]
struct CountingSink {
    resources: std::sync::atomic::AtomicUsize,
}

impl CountingSink {
    fn resources(&self) -> usize {
        self.resources.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl crystalline_service::subscribers::ToolListSink for CountingSink {
    async fn notify_tool_list_changed(&self) -> crystalline_service::subscribers::SinkDelivery {
        crystalline_service::subscribers::SinkDelivery::Delivered
    }

    async fn notify_resource_list_changed(&self) -> crystalline_service::subscribers::SinkDelivery {
        self.resources
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        crystalline_service::subscribers::SinkDelivery::Delivered
    }
}

/// A decision moves which of a domain's skills are served, so it is announced
/// to a subscriber, through both entry points (they share `provision_frozen`);
/// a status call moves nothing and announces nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_decision_change_is_announced() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    // A domain of its own: harbor's skills carry no description, so none of
    // them could ever be served.
    let eng_dir = sandbox.work.path().join("kb-eng");
    std::fs::create_dir_all(&eng_dir).unwrap();
    std::fs::write(
        eng_dir.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: eng\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# eng\n\n## Scope\n\n- Everything about eng\n\n## When to Use\n\n- Route here for eng questions\n\n## Provisioning\n\n- skills: skills\n",
    )
    .unwrap();
    write(
        &eng_dir,
        "skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: The alpha skill.\n---\n\n# alpha\n",
    );
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("eng".to_string(), DomainEntry::file(&eng_dir));
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    let alpha_served = |skills: Vec<crystalline_core::ServedSkill>| {
        skills
            .iter()
            .any(|s| s.uri() == "skill://domain/eng/alpha/SKILL.md")
    };
    assert!(!alpha_served(
        engine.served_skills(&Scope::Unrestricted).await.unwrap()
    ));

    let sink = Arc::new(CountingSink::default());
    let _g = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    engine
        .provision(&allow("eng"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(
        alpha_served(engine.served_skills(&Scope::Unrestricted).await.unwrap()),
        "the allow serves alpha"
    );
    assert_eq!(sink.resources(), 1);
    engine
        .provision_as_operator(&deny("eng"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(sink.resources(), 2);
    engine
        .provision(&ProvisionAction::Status, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(sink.resources(), 2, "status moves nothing");
    sandbox.finish();
}

// --- decisions decide what is served ----------------------------------------

/// Give harbor's two folder skills a description, so they can be served,
/// and register harbor with `decision` in an engine at the sandbox's
/// config path. The engine is synced, so a skill engram can be written.
async fn served_harbor(sandbox: &Sandbox, decision: Option<Provision>) -> Engine {
    write(
        &sandbox.harbor_dir,
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\ndescription: Reads the harbor's tide tables.\n---\n\nReads the harbor's tide tables.\n",
    );
    write(
        &sandbox.harbor_dir,
        "skills/storm-charts/SKILL.md",
        "---\nname: storm-charts\ndescription: Reads storm charts.\nmetadata:\n  provision: optional\n---\n\nReads storm charts.\n",
    );
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains.get_mut("harbor").unwrap().provision = decision;
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    engine.sync(None).await.unwrap();
    engine
}

/// Write the optional skill engram `knot-tying` into harbor through the
/// engine's own write path.
async fn write_knot_tying(engine: &Engine) {
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "harbor".to_string(),
            title: "Knot tying".to_string(),
            content: Some("## Steps\n\nTie the knot.".to_string()),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("skill".to_string()),
            tags: vec!["harbor".to_string()],
            status: None,
            metadata: Some(serde_json::json!({
                "name": "knot-tying",
                "description": "Ties the harbor's knots.",
                "version": "1.0.0",
                "metadata": {"provision": "optional"},
            })),
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
}

/// The names of the domain skills `scope` is served, sorted.
async fn domain_skill_names(engine: &Engine, scope: &Scope) -> Vec<String> {
    let mut names: Vec<String> = engine
        .served_skills(scope)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| {
            !matches!(
                s.origin,
                crystalline_core::served_skill::SkillOrigin::BuiltIn
            )
        })
        .map(|s| s.name)
        .collect();
    names.sort();
    names
}

/// An accounts store with `boss` (admin) and `ada` (editor), installed on
/// `engine`.
async fn accounts(sandbox: &Sandbox, engine: &Engine) -> (Arc<AuthStore>, Arc<DomainAccess>) {
    let auth = Arc::new(
        AuthStore::open(&sandbox.work.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("boss", "boss", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    auth.add_user("ada", "ada", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    let access = Arc::new(DomainAccess::new(auth.clone()));
    engine.set_domain_access(access.clone());
    (auth, access)
}

fn user(account: &str, admin: bool) -> Scope {
    Scope::User {
        account: account.to_string(),
        admin,
    }
}

fn agent(name: &str) -> Scope {
    Scope::Agent {
        name: name.to_string(),
        loops: crystalline_service::rest::AgentLoops::Both,
        token_id: 1,
        token_expires_at: String::new(),
    }
}

fn names(list: &[&str]) -> Vec<String> {
    strings(list)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_without_a_decision_gets_no_domain_skills_even_when_the_machine_allows() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    let (_auth, access) = accounts(&sandbox, &engine).await;

    assert_eq!(
        domain_skill_names(&engine, &user("ada", false)).await,
        Vec::<String>::new(),
        "the machine's allow is not ada's decision"
    );
    assert_eq!(
        domain_skill_names(&engine, &Scope::Unrestricted).await,
        names(&["tide-tables"])
    );

    access
        .set_provision_decision(
            "ada",
            "harbor",
            &Provision::Only(strings(&["skills/storm-charts"])),
        )
        .await
        .unwrap();
    assert_eq!(
        domain_skill_names(&engine, &user("ada", false)).await,
        names(&["storm-charts"])
    );
    assert_eq!(
        domain_skill_names(&engine, &Scope::Unrestricted).await,
        names(&["tide-tables"]),
        "ada's row does not move the machine's decision"
    );
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_is_served_what_config_yaml_selects() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(
        &sandbox,
        Some(Provision::All {
            except: Vec::new(),
            also: strings(&["skills/knot-tying"]),
        }),
    )
    .await;
    write_knot_tying(&engine).await;
    let (_auth, access) = accounts(&sandbox, &engine).await;

    let expected = names(&["knot-tying", "tide-tables"]);
    assert_eq!(
        domain_skill_names(&engine, &Scope::Unrestricted).await,
        expected
    );
    assert_eq!(
        domain_skill_names(&engine, &user("boss", true)).await,
        expected
    );

    access
        .set_provision_decision("boss", "harbor", &Provision::Deny)
        .await
        .unwrap();
    assert_eq!(
        domain_skill_names(&engine, &user("boss", true)).await,
        expected,
        "a stray account row for an admin changes nothing"
    );
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_made_agent_is_served_config_yaml() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    let (auth, _access) = accounts(&sandbox, &engine).await;
    for (name, by) in [
        ("helper", "boss"),
        ("nightly", crystalline_service::rest::CREATED_BY_CLI),
    ] {
        auth.add_agent(
            name,
            None,
            crystalline_service::rest::AgentLoops::Both,
            by,
            "",
            86_400,
        )
        .await
        .unwrap();
    }
    for name in ["helper", "nightly"] {
        assert_eq!(
            domain_skill_names(&engine, &agent(name)).await,
            names(&["tide-tables"]),
            "{name}"
        );
    }
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_made_agent_is_served_its_creators_rows() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    let (auth, access) = accounts(&sandbox, &engine).await;
    auth.add_agent(
        "aide",
        None,
        crystalline_service::rest::AgentLoops::Both,
        "ada",
        "",
        86_400,
    )
    .await
    .unwrap();
    access
        .set_provision_decision(
            "ada",
            "harbor",
            &Provision::Only(strings(&["skills/storm-charts"])),
        )
        .await
        .unwrap();
    assert_eq!(
        domain_skill_names(&engine, &agent("aide")).await,
        names(&["storm-charts"])
    );
    auth.set_disabled("ada", true).await.unwrap();
    assert_eq!(
        domain_skill_names(&engine, &agent("aide")).await,
        Vec::<String>::new(),
        "a disabled creator gives nothing"
    );
    sandbox.finish();
}

/// An agent whose creator was removed, and an agent whose own row is gone,
/// hold no decision, so they are served no domain skill, also where the
/// machine allows the domain and the creator had decided.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_with_no_creator_or_no_row_is_served_no_domain_skill() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    let (auth, access) = accounts(&sandbox, &engine).await;
    auth.add_user("cy", "cy", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    for (name, by) in [("aide", "ada"), ("scout", "cy")] {
        auth.add_agent(
            name,
            None,
            crystalline_service::rest::AgentLoops::Both,
            by,
            "",
            86_400,
        )
        .await
        .unwrap();
    }
    for account in ["ada", "cy"] {
        access
            .set_provision_decision(account, "harbor", &Provision::all())
            .await
            .unwrap();
    }
    for name in ["aide", "scout"] {
        assert_eq!(
            domain_skill_names(&engine, &agent(name)).await,
            names(&["tide-tables"]),
            "{name} goes by its creator's rows"
        );
    }

    auth.remove_user("ada").await.unwrap();
    auth.remove_agent("scout").await.unwrap();
    // Removing ada removes her rows too, so serving alone cannot tell
    // `Nobody` from a fall back to her account: ask the holder.
    for name in ["aide", "scout"] {
        assert_eq!(
            engine.decision_holder(&agent(name)).await.unwrap(),
            crystalline_service::DecisionHolder::Nobody,
            "{name}"
        );
    }
    for name in ["aide", "scout"] {
        assert_eq!(
            domain_skill_names(&engine, &agent(name)).await,
            Vec::<String>::new(),
            "{name}"
        );
        assert!(
            engine
                .served_skill(&agent(name), "domain/harbor", "tide-tables")
                .await
                .unwrap()
                .is_none(),
            "{name}"
        );
    }
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn served_skill_refuses_a_skill_the_callers_decision_leaves_out() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    let (_auth, _access) = accounts(&sandbox, &engine).await;
    assert!(
        engine
            .served_skill(&Scope::Unrestricted, "domain/harbor", "tide-tables")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .served_skill(&user("ada", false), "domain/harbor", "tide-tables")
            .await
            .unwrap()
            .is_none()
    );
    sandbox.finish();
}

/// With no accounts store, only the machine's own callers and an admin read
/// `config.yaml`; a member and an agent are served no domain skill (fail
/// closed).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_an_accounts_store_a_member_and_an_agent_get_no_domain_skills() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    for scope in [
        Scope::Unrestricted,
        Scope::Anonymous,
        Scope::OpenTierIdentity {
            account: "ada".to_string(),
        },
        user("boss", true),
    ] {
        assert_eq!(
            domain_skill_names(&engine, &scope).await,
            names(&["tide-tables"]),
            "{scope:?}"
        );
    }
    for scope in [user("ada", false), agent("helper")] {
        assert_eq!(
            domain_skill_names(&engine, &scope).await,
            Vec::<String>::new(),
            "{scope:?}"
        );
    }
    sandbox.finish();
}

/// A member who listens is told when their own decision moves their list,
/// and the machine's subscriber, whose list did not move, is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscribed_members_list_follows_their_own_decision() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    let (_auth, access) = accounts(&sandbox, &engine).await;
    let member = Arc::new(CountingSink::default());
    let machine = Arc::new(CountingSink::default());
    let _m = engine
        .register_list_sink(member.clone(), user("ada", false))
        .await;
    let _o = engine
        .register_list_sink(machine.clone(), Scope::Unrestricted)
        .await;

    access
        .set_provision_decision("ada", "harbor", &Provision::all())
        .await
        .unwrap();
    engine.announce_skills_changed().await;
    assert_eq!(member.resources(), 1, "ada's list gained tide-tables");
    assert_eq!(machine.resources(), 0, "the machine's list did not move");

    engine.announce_skills_changed().await;
    assert_eq!(member.resources(), 1, "nothing moved since");
    sandbox.finish();
}

/// A skill engram file that cannot be read leaves the skill out of the list
/// a subscriber is served, and out of its fingerprint too, so both ways are
/// announced: when the file stops being readable, and when it can be read
/// again. The fingerprint opens the file but reads none of its bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_file_that_cannot_be_read_moves_the_fingerprint_both_ways() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    write_skill_engram_file(&sandbox.harbor_dir, "rope-splicing", false);
    write_skill_assets(&sandbox.harbor_dir, "rope-splicing", 1);
    engine.sync(None).await.unwrap();
    let sink = Arc::new(CountingSink::default());
    let _s = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let file = sandbox
        .harbor_dir
        .join("assets/skills/rope-splicing/f0.txt");
    let serves_it = || async {
        domain_skill_names(&engine, &Scope::Unrestricted)
            .await
            .contains(&"rope-splicing".to_string())
    };
    assert!(serves_it().await);

    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    engine.announce_skills_changed().await;
    let unreadable = (sink.resources(), serves_it().await);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        unreadable,
        (1, false),
        "the skill left the list, and the subscriber was told"
    );

    engine.announce_skills_changed().await;
    assert_eq!(
        sink.resources(),
        2,
        "it came back, and the subscriber was told"
    );
    assert!(serves_it().await);
    engine.announce_skills_changed().await;
    assert_eq!(sink.resources(), 2, "nothing moved since");
    sandbox.finish();
}

// --- a decision goes to the store of whoever holds it ------------------------

/// Write the engine's config to the sandbox's config path, so
/// `Sandbox::saved_decision` reads what is on disk and a test can tell an
/// untouched file from a written one.
fn save_config(sandbox: &Sandbox, engine: &Engine) {
    crystalline_core::config::save_yaml(&sandbox.config_path, &engine.config()).unwrap();
}

/// The `decision` a status report gives `domain`.
fn status_decision(report: &serde_json::Value, domain: &str) -> String {
    report["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["domain"] == domain)
        .unwrap_or_else(|| panic!("no {domain} in {report}"))["decision"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_decision_writes_no_config_and_installs_nothing_on_this_machine() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    save_config(&sandbox, &engine);
    let (auth, _access) = accounts(&sandbox, &engine).await;
    let sink = Arc::new(CountingSink::default());
    let _s = engine
        .register_list_sink(sink.clone(), user("ada", false))
        .await;

    let report = engine
        .provision(&allow("harbor"), &user("ada", false))
        .await
        .unwrap();
    assert_eq!(report["decided"]["decision"], "allowed", "{report}");
    assert_eq!(report["harnesses"], serde_json::json!([]), "{report}");
    assert_eq!(report["pending"], serde_json::json!([]), "{report}");
    assert!(
        notices(&report).contains(
            &"Your decision on `harbor` is kept on your account `ada` on this server. It decides which of its skills this server gives you. Nothing is installed on this machine."
                .to_string()
        ),
        "{report}"
    );
    assert_eq!(sandbox.saved_decision(), None, "config.yaml is untouched");
    assert!(!sandbox.installed("skills/tide-tables/SKILL.md"));
    assert_eq!(
        auth.account_provision("ada", "harbor").await.unwrap(),
        Some(Provision::all())
    );
    assert_eq!(sink.resources(), 1, "ada's list moved and she is told");

    // A pick written as a map is kept on the account, so the notice about
    // older versions reading config.yaml does not apply.
    let report = engine
        .provision(
            &take("harbor", &["skills/storm-charts"]),
            &user("ada", false),
        )
        .await
        .unwrap();
    assert!(!has_older_versions_notice(&report), "{report}");
    assert!(
        notices(&report).iter().all(|n| !n.contains("config.yaml")),
        "{report}"
    );
    assert_eq!(sandbox.saved_decision(), None);
    assert!(!sandbox.installed("skills/storm-charts/SKILL.md"));
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admin_decision_writes_config_yaml_like_the_cli() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    save_config(&sandbox, &engine);
    let (auth, _access) = accounts(&sandbox, &engine).await;

    engine
        .provision(&allow("harbor"), &user("boss", true))
        .await
        .unwrap();
    assert_eq!(sandbox.saved_decision(), Some(Provision::all()));
    assert!(auth.account_provisions("boss").await.unwrap().is_empty());
    assert!(sandbox.installed("skills/tide-tables/SKILL.md"));
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn take_and_skip_name_skill_engrams_for_both_holders() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    write_knot_tying(&engine).await;
    let (auth, _access) = accounts(&sandbox, &engine).await;

    for scope in [Scope::Unrestricted, user("ada", false)] {
        engine
            .provision(&take("harbor", &["skills/knot-tying"]), &scope)
            .await
            .unwrap_or_else(|e| panic!("{scope:?}: {e}"));
        engine
            .provision(&skip("harbor", &["skills/knot-tying"]), &scope)
            .await
            .unwrap_or_else(|e| panic!("{scope:?}: {e}"));
        let err = engine
            .provision(&take("harbor", &["skills/knot-tyng"]), &scope)
            .await
            .unwrap_err();
        assert!(matches!(err, EngineError::Invalid(_)), "{scope:?}: {err}");
        let message = err.to_string();
        assert!(
            message.contains("does not ship `skills/knot-tyng`"),
            "{message}"
        );
        assert!(message.contains("`skills/knot-tying`"), "{message}");
    }
    // Both picks landed where their holder keeps them, and came out alike.
    let machine = sandbox.saved_decision();
    assert!(machine.is_some());
    assert_eq!(
        auth.account_provision("ada", "harbor").await.unwrap(),
        machine
    );
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_status_reports_the_accounts_decisions_and_no_harnesses() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    let (_auth, _access) = accounts(&sandbox, &engine).await;

    let status = engine
        .provision(&ProvisionAction::Status, &user("ada", false))
        .await
        .unwrap();
    assert_eq!(status_decision(&status, "harbor"), "undecided", "{status}");
    assert_eq!(status["harnesses"], serde_json::json!([]), "{status}");

    engine
        .provision(&deny("harbor"), &user("ada", false))
        .await
        .unwrap();
    let status = engine
        .provision(&ProvisionAction::Status, &user("ada", false))
        .await
        .unwrap();
    assert_eq!(status_decision(&status, "harbor"), "denied", "{status}");

    for scope in [Scope::Unrestricted, user("boss", true)] {
        let status = engine
            .provision(&ProvisionAction::Status, &scope)
            .await
            .unwrap();
        assert_eq!(
            status_decision(&status, "harbor"),
            "allowed",
            "{scope:?}: {status}"
        );
        assert_eq!(
            status["harnesses"].as_array().unwrap().len(),
            1,
            "{scope:?}: {status}"
        );
    }
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_never_changes_a_decision() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    save_config(&sandbox, &engine);
    let (auth, _access) = accounts(&sandbox, &engine).await;
    for (name, by) in [("helper", "boss"), ("aide", "ada")] {
        auth.add_agent(
            name,
            None,
            crystalline_service::rest::AgentLoops::Both,
            by,
            "",
            86_400,
        )
        .await
        .unwrap();
    }
    for name in ["helper", "aide"] {
        for action in [
            allow("harbor"),
            deny("harbor"),
            take("harbor", &["skills/storm-charts"]),
            skip("harbor", &["skills/tide-tables"]),
        ] {
            let err = engine.provision(&action, &agent(name)).await.unwrap_err();
            match err {
                EngineError::Forbidden(message) => assert_eq!(
                    message,
                    "An agent uses its owner's provisioning decision and cannot change it. Its owner decides with provision allow, deny, take or skip."
                ),
                other => panic!("{name} {action:?}: {other}"),
            }
        }
    }
    assert_eq!(sandbox.saved_decision(), None);
    assert!(auth.account_provisions("boss").await.unwrap().is_empty());
    assert!(auth.account_provisions("ada").await.unwrap().is_empty());
    sandbox.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_decision_on_a_virtual_or_hidden_domain_is_refused_like_the_machines() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let vault_dir = sandbox.work.path().join("kb-vault");
    std::fs::create_dir_all(&vault_dir).unwrap();
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    cfg.domains
        .insert("vault".to_string(), DomainEntry::file(&vault_dir));
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    let (auth, _access) = accounts(&sandbox, &engine).await;
    auth.set_domain_visibility("vault", true, "boss")
        .await
        .unwrap();

    let machine = engine
        .provision(&allow("notes"), &Scope::Unrestricted)
        .await
        .unwrap_err();
    let member = engine
        .provision(&allow("notes"), &user("ada", false))
        .await
        .unwrap_err();
    assert!(matches!(member, EngineError::Invalid(_)), "{member}");
    assert_eq!(member.to_string(), machine.to_string());

    let hidden = engine
        .provision(&allow("vault"), &user("ada", false))
        .await
        .unwrap_err()
        .to_string();
    let unknown = engine
        .provision(&allow("nowhere"), &user("ada", false))
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(hidden.replace("vault", "nowhere"), unknown);
    assert!(!unknown.contains("vault"), "{unknown}");
    assert!(auth.account_provisions("ada").await.unwrap().is_empty());
    sandbox.finish();
}

/// The listing a take or skip checks against names the same skill engrams
/// serving lists, with the author's optional mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_skill_engram_listing_names_what_serving_lists() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    write_knot_tying(&engine).await;

    let listing = engine
        .skill_engram_listing("harbor", &Scope::Unrestricted)
        .await
        .unwrap();
    let keys: Vec<&str> = listing.iter().map(|row| row.key.as_str()).collect();
    let served: Vec<String> = engine
        .all_domain_skills(&Scope::Unrestricted)
        .await
        .unwrap()
        .into_iter()
        .filter(|s| {
            matches!(
                s.origin,
                crystalline_core::served_skill::SkillOrigin::Engram { .. }
            )
        })
        .map(|s| s.provision_key())
        .collect();
    assert_eq!(keys, served);
    assert_eq!(keys, vec!["skills/knot-tying"]);
    assert_eq!(listing[0].name, "knot-tying");
    assert!(listing[0].optional);
    assert_eq!(
        listing[0].kind,
        crystalline_core::manifest::ArtifactType::Skills
    );
    assert!(
        engine
            .skill_engram_listing("nowhere", &Scope::Unrestricted)
            .await
            .unwrap()
            .is_empty()
    );
    sandbox.finish();
}

/// `provision` has something to offer when a domain declares provisioning or
/// holds a skill engram.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provisioning_is_offered_for_a_skill_engram_alone() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let plain = sandbox.work.path().join("kb-plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(
        plain.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: plain\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# plain\n\n## Scope\n\n- Plain knowledge\n\n## When to Use\n\n- Always\n",
    )
    .unwrap();
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("plain".to_string(), DomainEntry::file(&plain));
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    engine.sync(None).await.unwrap();
    assert!(!engine.provisioning_offered(&Scope::Unrestricted).await);

    std::fs::create_dir_all(plain.join("agent-skills")).unwrap();
    std::fs::write(
        plain.join("agent-skills/knot-tying.md"),
        "---\ntype: skill\ntitle: Knot tying\npermalink: agent-skills/knot-tying\ntags:\n- plain\nstatus: stable\nrecorded_at: 2026-12-01\nname: knot-tying\ndescription: Ties knots.\nversion: 1.0.0\n---\n\nTie the knot.\n",
    )
    .unwrap();
    engine.sync(None).await.unwrap();
    assert!(engine.provisioning_offered(&Scope::Unrestricted).await);
    sandbox.finish();
}

/// With no accounts store a member holds no decision, so there is nowhere
/// to keep one: refused, and nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_with_no_accounts_store_cannot_decide() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    save_config(&sandbox, &engine);
    let err = engine
        .provision(&allow("harbor"), &user("ada", false))
        .await
        .unwrap_err();
    match err {
        EngineError::Forbidden(message) => {
            assert_eq!(
                message,
                "There is no account here to keep this decision on."
            )
        }
        other => panic!("{other}"),
    }
    assert_eq!(sandbox.saved_decision(), None);
    assert!(!sandbox.installed("skills/tide-tables/SKILL.md"));
    sandbox.finish();
}

/// Write a skill engram file named `name` into `dir` by hand, as a sync or
/// a pull brings one: the write path refuses a name a folder skill has.
fn write_skill_engram_file(dir: &Path, name: &str, optional: bool) {
    let mark = if optional {
        "metadata:\n  provision: optional\n"
    } else {
        ""
    };
    write(
        dir,
        &format!("agent-skills/{name}.md"),
        &format!(
            "---\ntype: skill\ntitle: {name}\npermalink: agent-skills/{name}\ntags:\n- harbor\nstatus: stable\nrecorded_at: 2026-12-01\nname: {name}\ndescription: The {name} skill engram.\nversion: 1.0.0\n{mark}---\n\nUse it.\n"
        ),
    );
}

/// The `stale` list status gives `domain`.
fn status_stale(report: &serde_json::Value, domain: &str) -> serde_json::Value {
    report["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["domain"] == domain)
        .unwrap_or_else(|| panic!("no {domain} in {report}"))["stale"]
        .clone()
}

/// A taken skill engram is not a name the domain no longer ships: status
/// never tells the machine or a member to drop it. A name nothing ships
/// still is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_taken_skill_engram_is_never_stale() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains.get_mut("harbor").unwrap().provision = Some(Provision::Only(strings(&[
        "skills/knot-tying",
        "skills/old-charts",
    ])));
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    engine.sync(None).await.unwrap();
    write_knot_tying(&engine).await;
    let (_auth, access) = accounts(&sandbox, &engine).await;
    access
        .set_provision_decision(
            "ada",
            "harbor",
            &Provision::Only(strings(&["skills/knot-tying", "skills/old-charts"])),
        )
        .await
        .unwrap();
    for scope in [Scope::Unrestricted, user("ada", false)] {
        let status = engine
            .provision(&ProvisionAction::Status, &scope)
            .await
            .unwrap();
        assert_eq!(
            status_stale(&status, "harbor"),
            serde_json::json!(["skills/old-charts"]),
            "{scope:?}: {status}"
        );
    }
    sandbox.finish();
}

/// A skill engram and a folder skill of one name: which one is served
/// depends on the decision, so `take` and `skip` weigh both marks. A take
/// records the name when either is optional, a skip when either is
/// required, so a member can both get the skill and drop it, whichever row
/// marks it optional.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_name_is_taken_and_skipped_whichever_row_is_served() {
    use crystalline_core::served_skill::SkillOrigin;
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    // tide-tables: a required folder skill and an optional skill engram.
    write_skill_engram_file(&sandbox.harbor_dir, "tide-tables", true);
    // storm-charts: an optional folder skill and a required skill engram.
    write_skill_engram_file(&sandbox.harbor_dir, "storm-charts", false);
    engine.sync(None).await.unwrap();
    let (auth, _access) = accounts(&sandbox, &engine).await;
    let ada = user("ada", false);
    let origin = |skills: Vec<crystalline_core::ServedSkill>, name: &str| {
        skills
            .into_iter()
            .find(|s| s.name == name)
            .map(|s| match s.origin {
                SkillOrigin::Engram { .. } => "engram",
                SkillOrigin::Folder { .. } => "folder",
                _ => "other",
            })
    };

    engine.provision(&allow("harbor"), &ada).await.unwrap();
    let served = engine.served_skills(&ada).await.unwrap();
    assert_eq!(origin(served.clone(), "tide-tables"), Some("folder"));
    assert_eq!(origin(served, "storm-charts"), Some("engram"));

    // take: recorded in `also` for both names, and each name's optional
    // row is kept now, the skill engram winning the name.
    engine
        .provision(
            &take("harbor", &["skills/tide-tables", "skills/storm-charts"]),
            &ada,
        )
        .await
        .unwrap();
    assert_eq!(
        auth.account_provision("ada", "harbor").await.unwrap(),
        Some(Provision::All {
            except: Vec::new(),
            also: strings(&["skills/storm-charts", "skills/tide-tables"]),
        })
    );
    let served = engine.served_skills(&ada).await.unwrap();
    assert_eq!(origin(served.clone(), "tide-tables"), Some("engram"));
    assert_eq!(origin(served, "storm-charts"), Some("engram"));

    // skip under allow: recorded in `except`, and neither row is served.
    engine.provision(&allow("harbor"), &ada).await.unwrap();
    engine.provision(&deny("harbor"), &ada).await.unwrap();
    engine.provision(&allow("harbor"), &ada).await.unwrap();
    engine
        .provision(
            &skip("harbor", &["skills/tide-tables", "skills/storm-charts"]),
            &ada,
        )
        .await
        .unwrap();
    assert_eq!(
        auth.account_provision("ada", "harbor").await.unwrap(),
        Some(Provision::All {
            except: strings(&["skills/storm-charts", "skills/tide-tables"]),
            also: Vec::new(),
        })
    );
    let served = engine.served_skills(&ada).await.unwrap();
    assert_eq!(origin(served.clone(), "tide-tables"), None);
    assert_eq!(origin(served, "storm-charts"), None);
    sandbox.finish();
}

/// Two decisions of one account at once both land: the read of the current
/// decision and the write of the new one are not interleaved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_decisions_of_one_account_at_once_both_land() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    let (auth, _access) = accounts(&sandbox, &engine).await;
    let ada = user("ada", false);
    for _ in 0..10 {
        engine.provision(&allow("harbor"), &ada).await.unwrap();
        let take_storm = take("harbor", &["skills/storm-charts"]);
        let skip_tide = skip("harbor", &["skills/tide-tables"]);
        let (a, b) = tokio::join!(
            engine.provision(&take_storm, &ada),
            engine.provision(&skip_tide, &ada)
        );
        a.unwrap();
        b.unwrap();
        assert_eq!(
            auth.account_provision("ada", "harbor").await.unwrap(),
            Some(Provision::All {
                except: strings(&["skills/tide-tables"]),
                also: strings(&["skills/storm-charts"]),
            })
        );
    }
    sandbox.finish();
}

/// A member may decide on a domain defined by the environment, where the
/// machine is refused because `config.yaml` cannot keep it, and is then
/// served its skills.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_decides_on_an_env_defined_domain_the_machine_cannot() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    // Descriptions, so harbor's folder skills can be served.
    drop(served_harbor(&sandbox, None).await);
    let overlay = EnvOverlay::from_vars(vec![(
        "CRYSTALLINE_DOMAIN_COVE".to_string(),
        sandbox.harbor_dir.display().to_string(),
    )])
    .unwrap();
    let store = TursoStore::open_in_memory().await.unwrap();
    let engine = Engine::new(
        Arc::new(StoreLock::new(store)),
        GlobalConfig::default(),
        None,
        Some(sandbox.config_path.clone()),
    )
    .with_env_overlay(overlay);
    engine.sync(None).await.unwrap();
    let (_auth, _access) = accounts(&sandbox, &engine).await;

    let err = engine
        .provision(&allow("cove"), &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Conflict(_)), "{err}");

    let ada = user("ada", false);
    assert!(
        engine.provisioning_offered(&ada).await,
        "an env-defined domain's declaration offers a member the tool"
    );
    // The member is asked about it, where the machine, which cannot decide
    // there, is not.
    let pending_domains = |status: &serde_json::Value| -> Vec<String> {
        status["pending"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["domain"].as_str().unwrap().to_string())
            .collect()
    };
    let status = engine
        .provision(&ProvisionAction::Status, &ada)
        .await
        .unwrap();
    assert_eq!(pending_domains(&status), names(&["cove"]), "{status}");
    let status = engine
        .provision(&ProvisionAction::Status, &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(pending_domains(&status).is_empty(), "{status}");

    engine.provision(&allow("cove"), &ada).await.unwrap();
    assert_eq!(
        domain_skill_names(&engine, &ada).await,
        names(&["tide-tables"])
    );
    let status = engine
        .provision(&ProvisionAction::Status, &ada)
        .await
        .unwrap();
    assert!(pending_domains(&status).is_empty(), "{status}");
    assert_eq!(status_decision(&status, "cove"), "allowed", "{status}");
    assert!(!sandbox.config_path.exists());
    sandbox.finish();
}

/// A refused member decision announces nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_account_decision_announces_nothing() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    let (auth, _access) = accounts(&sandbox, &engine).await;
    let sink = Arc::new(CountingSink::default());
    let _s = engine
        .register_list_sink(sink.clone(), user("ada", false))
        .await;
    for action in [
        take("harbor", &["skills/fog-horns"]),
        allow("notes"),
        allow("nowhere"),
    ] {
        engine
            .provision(&action, &user("ada", false))
            .await
            .unwrap_err();
    }
    assert_eq!(sink.resources(), 0);
    assert!(auth.account_provisions("ada").await.unwrap().is_empty());
    sandbox.finish();
}

/// An agent is told it cannot change a decision even on a read-only
/// instance: the answer that lasts comes first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_on_a_read_only_instance_is_told_it_cannot_decide() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        true,
    )
    .await;
    let (auth, _access) = accounts(&sandbox, &engine).await;
    auth.add_agent(
        "helper",
        None,
        crystalline_service::rest::AgentLoops::Both,
        "boss",
        "",
        86_400,
    )
    .await
    .unwrap();
    let err = engine
        .provision(&allow("harbor"), &agent("helper"))
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Forbidden(_)), "{err}");
    let err = engine
        .provision(&allow("harbor"), &user("ada", false))
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::ReadOnly), "{err}");
    sandbox.finish();
}

/// `provision` is offered for a skill engram only in a domain the caller
/// may see.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provisioning_is_not_offered_for_a_hidden_domains_skill_engram() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let plain = sandbox.work.path().join("kb-plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(
        plain.join("MANIFEST.md"),
        "---\ntype: manifest\ntitle: plain\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# plain\n\n## Scope\n\n- Plain knowledge\n\n## When to Use\n\n- Always\n",
    )
    .unwrap();
    write_skill_engram_file(&plain, "knot-tying", false);
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("plain".to_string(), DomainEntry::file(&plain));
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    engine.sync(None).await.unwrap();
    let (auth, _access) = accounts(&sandbox, &engine).await;
    auth.set_domain_visibility("plain", true, "boss")
        .await
        .unwrap();
    assert!(engine.provisioning_offered(&Scope::Unrestricted).await);
    assert!(engine.provisioning_offered(&user("boss", true)).await);
    assert!(!engine.provisioning_offered(&user("ada", false)).await);
    sandbox.finish();
}

/// A `## Provisioning` section offers `provision` only to a caller who may
/// see the domain that declares it, so a member learns nothing about a
/// private domain from the tool's yes or no.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provisioning_is_not_offered_for_a_hidden_domains_declaration() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = engine_at(
        &sandbox.config_path,
        config_with_harbor(&sandbox.harbor_dir),
        false,
    )
    .await;
    engine.sync(None).await.unwrap();
    let (auth, _access) = accounts(&sandbox, &engine).await;
    assert!(engine.provisioning_offered(&user("ada", false)).await);
    auth.set_domain_visibility("harbor", true, "boss")
        .await
        .unwrap();
    assert!(engine.provisioning_offered(&Scope::Unrestricted).await);
    assert!(engine.provisioning_offered(&user("boss", true)).await);
    assert!(
        !engine.provisioning_offered(&user("ada", false)).await,
        "a declaration in a domain ada may not see offers ada nothing"
    );
    sandbox.finish();
}

/// No decision can be recorded on a virtual domain, so its skill engram
/// offers `provision` nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provisioning_is_not_offered_for_a_virtual_domains_skill_engram() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    engine.sync(None).await.unwrap();
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "notes".to_string(),
            title: "Knot tying".to_string(),
            content: Some("## Steps\n\nTie the knot.".to_string()),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("skill".to_string()),
            tags: vec!["notes".to_string()],
            status: None,
            metadata: Some(serde_json::json!({
                "name": "knot-tying",
                "description": "Ties knots.",
                "version": "1.0.0",
            })),
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    assert!(
        !engine
            .skill_engram_listing("notes", &Scope::Unrestricted)
            .await
            .unwrap()
            .is_empty(),
        "the skill engram is there"
    );
    assert!(!engine.provisioning_offered(&Scope::Unrestricted).await);
    sandbox.finish();
}

/// An account row for a virtual domain (no decision can be recorded there,
/// so it can only come from before the domain turned virtual or from a door
/// that skips the check) is ignored: the member is served none of that
/// domain's skill engrams, by the list or by a single read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_row_for_a_virtual_domain_serves_nothing() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    engine.sync(None).await.unwrap();
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "notes".to_string(),
            title: "Knot tying".to_string(),
            content: Some("## Steps\n\nTie the knot.".to_string()),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("skill".to_string()),
            tags: vec!["notes".to_string()],
            status: None,
            metadata: Some(serde_json::json!({
                "name": "knot-tying",
                "description": "Ties knots.",
                "version": "1.0.0",
            })),
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    let (_auth, access) = accounts(&sandbox, &engine).await;
    // The store's own door: the engine refuses this decision.
    access
        .set_provision_decision("ada", "notes", &Provision::all())
        .await
        .unwrap();

    assert_eq!(
        domain_skill_names(&engine, &user("ada", false)).await,
        Vec::<String>::new()
    );
    assert!(
        engine
            .served_skill(&user("ada", false), "domain/notes", "knot-tying")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        domain_skill_names(&engine, &Scope::Unrestricted).await,
        Vec::<String>::new(),
        "the machine, undecided there, is served none of it either"
    );
    // The member's status agrees with serving: no decision there.
    let status = engine
        .provision(&ProvisionAction::Status, &user("ada", false))
        .await
        .unwrap();
    assert_eq!(
        status["virtual_with_decision"],
        serde_json::json!([]),
        "{status}"
    );
    assert_eq!(status_decision(&status, "notes"), "undecided", "{status}");
    sandbox.finish();
}

/// The `generated.by` of the one skill engram file `name` under `dir`.
fn generated_by(dir: &Path, name: &str) -> String {
    let path = dir.join("agent-skills").join(format!("{name}.md"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    crystalline_core::parse::parse_engram(&text)
        .unwrap()
        .frontmatter
        .generated
        .expect("a written engram carries its provenance")
        .by
}

/// A sighting as the test reads it: name, served, author.
type Seen = (String, bool, Option<String>);

async fn sightings_of(engine: &Engine, domain: &str) -> Vec<Seen> {
    engine
        .skill_sightings()
        .await
        .unwrap()
        .skills
        .into_iter()
        .filter(|s| s.domain == domain)
        .map(|s| (s.name, s.served, s.author))
        .collect()
}

fn seen(name: &str, served: bool, author: Option<&str>) -> Seen {
    (name.to_string(), served, author.map(str::to_string))
}

/// Every domain skill of this server is sighted with whether the machine's
/// own decision selects it: a required folder skill under allow is served,
/// an optional one nobody took is not, and an optional skill engram nobody
/// took is not either, named with its author. No built-in is among them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skill_sightings_name_every_domain_skill_with_the_machines_selection() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    write_knot_tying(&engine).await;
    let author = generated_by(&sandbox.harbor_dir, "knot-tying");

    let all = engine.skill_sightings().await.unwrap();
    assert_eq!(all.domains, ["harbor"]);
    assert!(all.skills.iter().all(|s| s.domain == "harbor"), "{all:?}");
    assert_eq!(
        sightings_of(&engine, "harbor").await,
        vec![
            seen("knot-tying", false, Some(&author)),
            seen("storm-charts", false, None),
            seen("tide-tables", true, None),
        ]
    );

    // A take serves the two optional skills.
    engine
        .provision(
            &take("harbor", &["skills/knot-tying", "skills/storm-charts"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        sightings_of(&engine, "harbor").await,
        vec![
            seen("knot-tying", true, Some(&author)),
            seen("storm-charts", true, None),
            seen("tide-tables", true, None),
        ]
    );
    sandbox.finish();
}

/// A skill engram and a folder skill of one name give one sighting, served
/// as serving resolves the clash: the decision first, then the engram wins.
/// The author is the engram's only when the engram is the one served. A
/// folder skill serving cannot serve (no description) is no sighting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_name_is_sighted_once_as_the_machine_is_served() {
    use crystalline_core::served_skill::SkillOrigin;
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    // tide-tables: a required folder skill and an optional skill engram.
    write_skill_engram_file(&sandbox.harbor_dir, "tide-tables", true);
    write(
        &sandbox.harbor_dir,
        "agent-skills/tide-tables.md",
        &std::fs::read_to_string(sandbox.harbor_dir.join("agent-skills/tide-tables.md"))
            .unwrap()
            .replacen(
                "recorded_at: 2026-12-01\n",
                "recorded_at: 2026-12-01\ngenerated:\n  by: human:ada\n  at: 2026-12-01T10:00:00+00:00\n",
                1,
            ),
    );
    // A folder skill serving leaves out: its SKILL.md has no description.
    write(
        &sandbox.harbor_dir,
        "skills/broken-oar/SKILL.md",
        "---\nname: broken-oar\n---\n\nNo description.\n",
    );
    engine.sync(None).await.unwrap();
    let origin = |skills: Vec<crystalline_core::ServedSkill>, name: &str| {
        skills
            .into_iter()
            .find(|s| s.name == name)
            .map(|s| matches!(s.origin, SkillOrigin::Engram { .. }))
    };

    // Allow: the optional engram is left out, so the folder skill is served.
    assert_eq!(
        origin(
            engine.served_skills(&Scope::Unrestricted).await.unwrap(),
            "tide-tables"
        ),
        Some(false)
    );
    let sightings = sightings_of(&engine, "harbor").await;
    assert!(
        sightings.contains(&seen("tide-tables", true, None)),
        "{sightings:?}"
    );
    assert_eq!(
        sightings
            .iter()
            .filter(|(name, ..)| name == "tide-tables")
            .count(),
        1
    );
    assert!(
        !sightings.iter().any(|(name, ..)| name == "broken-oar"),
        "{sightings:?}"
    );

    // A take serves the engram, and the sighting carries its author.
    engine
        .provision(
            &take("harbor", &["skills/tide-tables"]),
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(
        origin(
            engine.served_skills(&Scope::Unrestricted).await.unwrap(),
            "tide-tables"
        ),
        Some(true)
    );
    assert!(sightings_of(&engine, "harbor").await.contains(&seen(
        "tide-tables",
        true,
        Some("human:ada")
    )),);
    sandbox.finish();
}

/// An undecided domain sights its skills, none of them served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undecided_domain_sights_its_skills_unserved() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    assert_eq!(
        sightings_of(&engine, "harbor").await,
        vec![
            seen("storm-charts", false, None),
            seen("tide-tables", false, None)
        ]
    );
    sandbox.finish();
}

/// The control socket answers `skill_sightings` with the engine's listing,
/// in the shape `client::skill_sightings` reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_control_socket_answers_skill_sightings() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = Arc::new(served_harbor(&sandbox, Some(Provision::all())).await);
    let answer = crystalline_service::control::answer_for_test(
        engine.clone(),
        &serde_json::json!({ "v": 1, "cmd": "skill_sightings" }),
    )
    .await;
    assert_eq!(answer["ok"], true, "{answer}");
    let sightings: crystalline_core::provision::SkillSightings =
        serde_json::from_value(answer["data"]["sightings"].clone()).unwrap();
    assert_eq!(sightings, engine.skill_sightings().await.unwrap());
    assert!(
        sightings
            .skills
            .iter()
            .any(|s| s.name == "tide-tables" && s.served && s.author.is_none()),
        "{sightings:?}"
    );
    sandbox.finish();
}

/// Write `count` one-byte files into the asset folder of the skill engram
/// `name`, more than a skill may carry when `count` is over the limit.
fn write_skill_assets(dir: &Path, name: &str, count: usize) {
    for i in 0..count {
        write(dir, &format!("assets/skills/{name}/f{i}.txt"), "x");
    }
}

/// A skill engram over the skill limits is not served, so it is sighted as
/// not served, by the sizes its attachment rows record and no read of its
/// bytes. Where a folder skill shares its name, the folder skill is what
/// serving falls back to, so the sighting is served with no author.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_over_limit_skill_engram_is_sighted_as_not_served() {
    use crystalline_core::served_skill::{SKILL_FILE_LIMIT, SkillOrigin};
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    // knot-tying: a required skill engram with too many files.
    write_skill_engram_file(&sandbox.harbor_dir, "knot-tying", false);
    write_skill_assets(&sandbox.harbor_dir, "knot-tying", SKILL_FILE_LIMIT + 1);
    // tide-tables: a required skill engram with too many files beside the
    // required folder skill.
    write_skill_engram_file(&sandbox.harbor_dir, "tide-tables", false);
    write_skill_assets(&sandbox.harbor_dir, "tide-tables", SKILL_FILE_LIMIT + 1);
    // A required skill engram within the limits is served.
    write_skill_engram_file(&sandbox.harbor_dir, "rope-splicing", false);
    write_skill_assets(&sandbox.harbor_dir, "rope-splicing", 2);
    engine.sync(None).await.unwrap();

    let served = engine.served_skills(&Scope::Unrestricted).await.unwrap();
    let origin = |name: &str| {
        served
            .iter()
            .find(|s| s.name == name)
            .map(|s| matches!(s.origin, SkillOrigin::Engram { .. }))
    };
    assert_eq!(origin("knot-tying"), None);
    assert_eq!(origin("tide-tables"), Some(false));
    assert_eq!(origin("rope-splicing"), Some(true));

    let sightings = sightings_of(&engine, "harbor").await;
    let of = |name: &str| sightings.iter().find(|s| s.0 == name).cloned().unwrap();
    assert!(!of("knot-tying").1, "{sightings:?}");
    assert_eq!(of("tide-tables"), seen("tide-tables", true, None));
    assert!(of("rope-splicing").1, "{sightings:?}");
    sandbox.finish();
}

/// A skill that appears while its domain is denied is seen, so allowing
/// the domain later says nothing about it. One that appears after the
/// allow is new.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_seen_while_its_domain_was_denied_is_not_new_once_allowed() {
    use crystalline_core::harness::HarnessKind;
    use crystalline_core::provision::new_skill_notices;
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::Deny)).await;
    let seen_path = sandbox.work.path().join("skills-seen.json");
    let say = |sightings| new_skill_notices(&seen_path, HarnessKind::ClaudeCode, &sightings);

    assert!(say(engine.skill_sightings().await.unwrap()).is_empty());
    write_skill_engram_file(&sandbox.harbor_dir, "knot-tying", false);
    engine.sync(None).await.unwrap();
    assert!(say(engine.skill_sightings().await.unwrap()).is_empty());

    engine
        .provision(&allow("harbor"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(say(engine.skill_sightings().await.unwrap()).is_empty());

    write_skill_engram_file(&sandbox.harbor_dir, "rope-splicing", false);
    engine.sync(None).await.unwrap();
    assert_eq!(
        say(engine.skill_sightings().await.unwrap()),
        ["New skill `rope-splicing` in `harbor`."]
    );
    sandbox.finish();
}

/// The messages of the `WARN` events logged while it is installed.
#[derive(Clone, Default)]
struct WarnLines(Arc<std::sync::Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarnLines {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        struct Message<'a>(&'a mut String);
        impl tracing::field::Visit for Message<'_> {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0.push_str(&format!("{value:?}"));
                }
            }
        }
        if *event.metadata().level() == tracing::Level::WARN {
            let mut line = String::new();
            event.record(&mut Message(&mut line));
            self.0.lock().unwrap().push(line);
        }
    }
}

/// A domain whose skills cannot all be listed is left out of the sightings
/// whole (in neither `domains` nor `skills`), and every other domain is
/// still listed, so one broken folder never turns the notice off for the
/// rest, and a warning names it. Once the folder reads again, the domain is
/// new to the harness and is seeded silently.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_skills_folder_leaves_only_its_domain_out_of_the_sightings() {
    use crystalline_core::harness::HarnessKind;
    use crystalline_core::provision::new_skill_notices;
    use std::os::unix::fs::PermissionsExt;
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let cove_dir = sandbox.work.path().join("kb-cove");
    write_skill_engram_file(&cove_dir, "rope-splicing", false);
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains
        .insert("cove".to_string(), DomainEntry::file(&cove_dir));
    for domain in ["harbor", "cove"] {
        cfg.domains.get_mut(domain).unwrap().provision = Some(Provision::all());
    }
    let engine = Arc::new(engine_at(&sandbox.config_path, cfg, false).await);
    engine.sync(None).await.unwrap();
    let seen_path = sandbox.work.path().join("skills-seen.json");
    let say = |sightings| new_skill_notices(&seen_path, HarnessKind::ClaudeCode, &sightings);

    let skills = sandbox.harbor_dir.join("skills");
    std::fs::set_permissions(&skills, std::fs::Permissions::from_mode(0o000)).unwrap();
    let logs = WarnLines::default();
    let listed = {
        use tracing_subscriber::layer::SubscriberExt as _;
        let _logs =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
        engine.skill_sightings().await
    };
    let answer = crystalline_service::control::answer_for_test(
        engine.clone(),
        &serde_json::json!({ "v": 1, "cmd": "skill_sightings" }),
    )
    .await;
    std::fs::set_permissions(&skills, std::fs::Permissions::from_mode(0o755)).unwrap();
    let listed = listed.unwrap();
    assert_eq!(listed.domains, ["cove"], "{listed:?}");
    assert!(
        listed
            .skills
            .iter()
            .all(|s| s.domain == "cove" && s.name == "rope-splicing" && s.served),
        "{listed:?}"
    );
    assert_eq!(listed.skills.len(), 1, "{listed:?}");
    let warned = logs.0.lock().unwrap().clone();
    assert!(
        warned
            .iter()
            .any(|line| line.contains("leaves out domain `harbor`")),
        "the domain left out is named in a warning: {warned:?}"
    );
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(say(listed).is_empty(), "the first session seeds silently");

    // harbor reads again: it is new to the harness, so it is seeded
    // silently, and a skill that appears in cove later is named.
    assert!(say(engine.skill_sightings().await.unwrap()).is_empty());
    write_skill_engram_file(&cove_dir, "knot-tying", false);
    engine.sync(None).await.unwrap();
    assert_eq!(
        say(engine.skill_sightings().await.unwrap()),
        ["New skill `knot-tying` in `cove`."]
    );
    sandbox.finish();
}

/// A selected skill engram with a file serving cannot open is sighted as
/// not served, as serving leaves it out; once the file opens again it is
/// served. The sightings open the file but read none of its bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_engram_with_a_file_that_cannot_be_opened_is_sighted_as_not_served() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, Some(Provision::all())).await;
    write_skill_engram_file(&sandbox.harbor_dir, "rope-splicing", false);
    write_skill_assets(&sandbox.harbor_dir, "rope-splicing", 1);
    engine.sync(None).await.unwrap();
    let served = |sightings: Vec<Seen>| {
        sightings
            .into_iter()
            .find(|(name, ..)| name == "rope-splicing")
            .map(|(_, served, _)| served)
    };
    assert_eq!(served(sightings_of(&engine, "harbor").await), Some(true));

    let file = sandbox
        .harbor_dir
        .join("assets/skills/rope-splicing/f0.txt");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let sighted = served(sightings_of(&engine, "harbor").await);
    let serving = domain_skill_names(&engine, &Scope::Unrestricted).await;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(sighted, Some(false));
    assert!(
        !serving.contains(&"rope-splicing".to_string()),
        "{serving:?}"
    );
    assert_eq!(served(sightings_of(&engine, "harbor").await), Some(true));
    sandbox.finish();
}

// --- skill engrams as files -------------------------------------------------

const SPLICE_SH: &str = "#!/bin/sh\necho splicing\n";

/// harbor (a file domain) with the skill engram `rope-splicing` and its
/// script, and its folder skills; notes (a virtual domain) with the skill
/// engram `knot-tying`. Both allowed in config.yaml.
async fn harbor_and_notes_with_skill_engrams(sandbox: &Sandbox) -> Engine {
    write_skill_engram_file(&sandbox.harbor_dir, "rope-splicing", false);
    write(
        &sandbox.harbor_dir,
        "assets/skills/rope-splicing/scripts/splice.sh",
        SPLICE_SH,
    );
    write(
        &sandbox.harbor_dir,
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\ndescription: Reads the harbor's tide tables.\n---\n\nReads the tides.\n",
    );
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains.get_mut("harbor").unwrap().provision = Some(Provision::all());
    cfg.domains.insert(
        "notes".to_string(),
        DomainEntry {
            provision: Some(Provision::all()),
            ..DomainEntry::virtual_domain()
        },
    );
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    engine.sync(None).await.unwrap();
    engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: "notes".to_string(),
            title: "Knot tying".to_string(),
            content: Some("## Steps\n\nTie the knot.".to_string()),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("skill".to_string()),
            tags: vec!["notes".to_string()],
            status: None,
            metadata: Some(serde_json::json!({
                "name": "knot-tying",
                "description": "Ties knots.",
                "version": "1.0.0",
            })),
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
    engine
}

fn qualified(skills: &[crystalline_core::served_skill::ServedSkill]) -> Vec<String> {
    let mut names: Vec<String> = skills.iter().map(|s| s.qualified_name()).collect();
    names.sort();
    names
}

/// The skill engrams the daemon hands out to be copied are its file and
/// virtual domains' skill engrams, no folder skill: by digest alone first,
/// then with the very bytes a single skill read (what `skills/get` and
/// `resources/read` answer) serves, each with its digest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn served_skill_files_are_the_bytes_mcp_serves() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = harbor_and_notes_with_skill_engrams(&sandbox).await;

    let listed = engine.served_skill_files(&[]).await.unwrap();
    assert_eq!(
        qualified(&listed),
        ["harbor/rope-splicing", "notes/knot-tying"],
        "no folder skill: {listed:?}"
    );
    for file in listed.iter().flat_map(|s| &s.files) {
        assert!(file.bytes.is_empty(), "{}: digests only", file.path);
        assert!(
            file.sha256
                .as_deref()
                .is_some_and(|d| d.starts_with("sha256:")),
            "{}",
            file.path
        );
    }

    let pairs = vec![
        ("harbor".to_string(), "rope-splicing".to_string()),
        ("notes".to_string(), "knot-tying".to_string()),
    ];
    let read = engine.served_skill_files(&pairs).await.unwrap();
    assert_eq!(qualified(&read), qualified(&listed));
    for skill in &read {
        let served = engine
            .served_skill(&Scope::Unrestricted, &skill.prefix, &skill.name)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            skill.files.iter().map(|f| &f.path).collect::<Vec<_>>(),
            served.files.iter().map(|f| &f.path).collect::<Vec<_>>()
        );
        let digests = listed
            .iter()
            .find(|s| s.qualified_name() == skill.qualified_name())
            .unwrap();
        for file in &skill.files {
            assert_eq!(
                file.bytes,
                served.file(&file.path).unwrap().bytes,
                "{}",
                file.path
            );
            let digest = format!(
                "sha256:{}",
                crystalline_core::provision::sha256_hex(&file.bytes)
            );
            assert_eq!(
                file.sha256.as_deref(),
                Some(digest.as_str()),
                "{}",
                file.path
            );
            assert_eq!(digests.file(&file.path).unwrap().sha256, file.sha256);
        }
    }
    let splice = read
        .iter()
        .find(|s| s.name == "rope-splicing")
        .and_then(|s| s.file("scripts/splice.sh"))
        .unwrap();
    assert_eq!(splice.bytes, SPLICE_SH.as_bytes());

    // Only the named skill carries its bytes.
    let one = engine.served_skill_files(&pairs[1..]).await.unwrap();
    for skill in &one {
        let has_bytes = skill.files.iter().any(|f| !f.bytes.is_empty());
        assert_eq!(has_bytes, skill.name == "knot-tying", "{}", skill.name);
    }
    sandbox.finish();
}

/// The `served_skills` control command answers what the engine lists, bytes
/// in base64, and the client side reads it back unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_served_skills_command_carries_digests_and_bytes() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = Arc::new(harbor_and_notes_with_skill_engrams(&sandbox).await);
    let answer = crystalline_service::control::answer_for_test(
        engine.clone(),
        &serde_json::json!({ "v": 1, "cmd": "served_skills", "with_bytes": [["harbor", "rope-splicing"]] }),
    )
    .await;
    assert_eq!(answer["ok"], true, "{answer}");
    let skills: Vec<_> = answer["data"]["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| crystalline_service::control::served_skill_from_json(v).unwrap())
        .collect();
    let direct = engine
        .served_skill_files(&[("harbor".to_string(), "rope-splicing".to_string())])
        .await
        .unwrap();
    assert_eq!(skills, direct);
    sandbox.finish();
}

/// An apply through the MCP tool reconciles every domain's skill engrams,
/// a hidden one's too, but the report names no file of a domain the caller
/// may not see. `harbor`'s folder skill is the control.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_apply_report_lists_no_action_of_a_hidden_domain() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = harbor_and_notes_with_skill_engrams(&sandbox).await;
    let auth = Arc::new(
        AuthStore::open(&sandbox.work.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    auth.add_user("keeper", "keeper", None, Role::Admin, "pw12345678")
        .await
        .unwrap();
    auth.set_domain_visibility("notes", true, "keeper")
        .await
        .unwrap();
    engine.set_domain_access(Arc::new(DomainAccess::new(auth)));
    assert_eq!(
        engine.hidden_domains(&Scope::Anonymous).await.unwrap(),
        Some(std::collections::HashSet::from(["notes".to_string()])),
    );

    let theirs = engine
        .provision(&ProvisionAction::Apply, &Scope::Anonymous)
        .await
        .unwrap();
    let copied = sandbox.installed("skills/knot-tying/SKILL.md");
    sandbox.finish();

    assert!(copied, "the hidden domain's skill engram was copied");
    let text = theirs.to_string();
    assert!(text.contains("tide-tables"), "a real report: {text}");
    assert!(
        !text.contains("knot-tying"),
        "no action of the hidden domain: {text}"
    );
}

// --- the default a domain's MANIFEST sets (`provisioning: allow`) -------------

/// Set the `provisioning` key of harbor's MANIFEST on disk, or take it out.
fn set_provisioning(sandbox: &Sandbox, value: Option<&str>) {
    let path = sandbox.harbor_dir.join("MANIFEST.md");
    let text: String = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("provisioning:"))
        .map(|line| format!("{line}\n"))
        .collect();
    let head = value.map_or("title: harbor\n".to_string(), |v| {
        format!("title: harbor\nprovisioning: {v}\n")
    });
    std::fs::write(&path, text.replacen("title: harbor\n", &head, 1)).unwrap();
}

/// [`served_harbor`] with nobody's decision and `provisioning: allow`.
async fn default_harbor(sandbox: &Sandbox) -> Engine {
    set_provisioning(sandbox, Some("allow"));
    served_harbor(sandbox, None).await
}

async fn status_of(engine: &Engine, scope: &Scope) -> String {
    let status = engine
        .provision(&ProvisionAction::Status, scope)
        .await
        .unwrap();
    status_decision(&status, "harbor")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_decided_nothing_is_served_what_the_domain_allows() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = default_harbor(&sandbox).await;
    let (auth, _access) = accounts(&sandbox, &engine).await;
    auth.add_user("bob", "bob", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    for (name, by) in [("aide", "ada"), ("orphan", "gone")] {
        auth.add_agent(
            name,
            None,
            crystalline_service::rest::AgentLoops::Both,
            by,
            "",
            86_400,
        )
        .await
        .unwrap();
    }
    let ada = user("ada", false);
    let served = |scope: Scope| {
        let engine = &engine;
        async move { domain_skill_names(engine, &scope).await }
    };

    assert_eq!(served(ada.clone()).await, names(&["tide-tables"]));
    assert_eq!(status_of(&engine, &ada).await, "default");
    assert_eq!(served(agent("aide")).await, names(&["tide-tables"]));
    assert!(
        auth.account_provisions("ada").await.unwrap().is_empty(),
        "the default is never stored"
    );
    // A caller nobody decides for gets nothing, and its status says so.
    assert_eq!(served(agent("orphan")).await, names(&[]));
    assert_eq!(status_of(&engine, &agent("orphan")).await, "undecided");

    // A take keeps the rest, a skip leaves one out, a deny leaves nothing.
    for (action, left, decision) in [
        (
            take("harbor", &["skills/storm-charts"]),
            vec!["storm-charts", "tide-tables"],
            Provision::All {
                except: vec![],
                also: strings(&["skills/storm-charts"]),
            },
        ),
        (deny("harbor"), vec![], Provision::Deny),
    ] {
        engine.provision(&action, &ada).await.unwrap();
        assert_eq!(served(ada.clone()).await, names(&left), "{action:?}");
        assert_eq!(served(agent("aide")).await, names(&left), "{action:?}");
        assert_eq!(
            auth.account_provision("ada", "harbor").await.unwrap(),
            Some(decision)
        );
    }
    let bob = user("bob", false);
    assert_eq!(
        served(bob.clone()).await,
        names(&["tide-tables"]),
        "bob's default is his own"
    );
    engine
        .provision(&skip("harbor", &["skills/tide-tables"]), &bob)
        .await
        .unwrap();
    assert_eq!(served(bob).await, names(&[]));
    assert_eq!(
        auth.account_provision("bob", "harbor").await.unwrap(),
        Some(Provision::All {
            except: strings(&["skills/tide-tables"]),
            also: vec![],
        }),
        "a skip from the default keeps everything else"
    );
    sandbox.finish();
}

/// The person did decide, perhaps to deny, so the default must not stand in
/// for a row that cannot be read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_account_decision_that_cannot_be_read_gets_no_default() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = default_harbor(&sandbox).await;
    let (_auth, access) = accounts(&sandbox, &engine).await;
    let ada = user("ada", false);
    access
        .set_provision_decision("ada", "harbor", &Provision::Deny)
        .await
        .unwrap();
    let db = turso::Builder::new_local(sandbox.work.path().join("web-auth.db").to_str().unwrap())
        .build()
        .await
        .unwrap();
    db.connect()
        .unwrap()
        .execute(
            "UPDATE account_provision SET decision = '{\"newer\":1}' WHERE account = 'ada'",
            (),
        )
        .await
        .unwrap();
    assert_eq!(domain_skill_names(&engine, &ada).await, names(&[]));
    assert_eq!(status_of(&engine, &ada).await, "undecided");
    sandbox.finish();
}

/// The machine: the same default, and an explicit run installs it. A change
/// starts from everything the default brought.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_machine_runs_on_the_default_and_a_skip_keeps_the_rest() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = default_harbor(&sandbox).await;
    save_config(&sandbox, &engine);
    let owner = Scope::Unrestricted;
    assert_eq!(status_of(&engine, &owner).await, "default");
    assert_eq!(
        domain_skill_names(&engine, &owner).await,
        names(&["tide-tables"])
    );
    let report = engine
        .provision(&ProvisionAction::Apply, &owner)
        .await
        .unwrap();
    assert_eq!(report["pending"], serde_json::json!([]), "{report}");
    let told = notices(&report);
    assert!(
        told.iter().any(|n| n.contains("`provisioning: allow`")
            && n.contains("`skills/tide-tables`")
            && n.contains("`agents/quartermaster`")),
        "{told:?}"
    );
    assert!(sandbox.installed("skills/tide-tables/SKILL.md"));
    assert!(sandbox.installed("agents/quartermaster.md"));
    assert!(!sandbox.installed("skills/storm-charts/SKILL.md"));
    assert_eq!(sandbox.saved_decision(), None, "never stored");

    let report = engine
        .provision(&skip("harbor", &["skills/tide-tables"]), &owner)
        .await
        .unwrap();
    assert!(
        !notices(&report)
            .iter()
            .any(|n| n.contains("`provisioning: allow`")),
        "{report}"
    );
    assert_eq!(
        sandbox.saved_decision(),
        Some(Provision::All {
            except: strings(&["skills/tide-tables"]),
            also: vec![],
        })
    );
    assert!(!sandbox.installed("skills/tide-tables/SKILL.md"));
    assert!(sandbox.installed("agents/quartermaster.md"));
    sandbox.finish();
}

/// The daemon and the static fallback start a pick from the same default.
#[tokio::test]
async fn the_fallback_starts_from_the_default_too() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    set_provisioning(&sandbox, Some("allow"));
    let cfg = config_with_harbor(&sandbox.harbor_dir);
    crystalline_core::config::save_yaml(&sandbox.config_path, &cfg).unwrap();
    crystalline_service::client::provision(
        "take",
        Some("harbor"),
        &strings(&["skills/storm-charts"]),
        Some(&sandbox.config_path),
    )
    .await
    .unwrap();
    assert_eq!(
        sandbox.saved_decision(),
        Some(Provision::All {
            except: vec![],
            also: strings(&["skills/storm-charts"]),
        }),
        "not only the one taken"
    );
    assert!(sandbox.installed("skills/tide-tables/SKILL.md"));
    sandbox.finish();
}

/// `ask`, `allow`, `ask` by hand: what is served follows at the next full
/// sync and every listener without a decision is told, while a stored deny
/// stays as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hand_turned_key_moves_the_served_list_and_tells_the_listeners() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    let (auth, access) = accounts(&sandbox, &engine).await;
    auth.add_user("bob", "bob", None, Role::Editor, "pw12345678")
        .await
        .unwrap();
    access
        .set_provision_decision("bob", "harbor", &Provision::Deny)
        .await
        .unwrap();
    let bob = user("bob", false);
    let decided = Arc::new(CountingSink::default());
    let _d = engine
        .register_list_sink(decided.clone(), bob.clone())
        .await;
    let member = Arc::new(CountingSink::default());
    let owner = Arc::new(CountingSink::default());
    let _m = engine
        .register_list_sink(member.clone(), user("ada", false))
        .await;
    let _o = engine
        .register_list_sink(owner.clone(), Scope::Unrestricted)
        .await;
    engine.sync(None).await.unwrap();
    assert_eq!((member.resources(), owner.resources()), (0, 0));

    set_provisioning(&sandbox, Some("allow"));
    engine.sync(None).await.unwrap();
    assert_eq!(
        domain_skill_names(&engine, &user("ada", false)).await,
        names(&["tide-tables"])
    );
    assert_eq!((member.resources(), owner.resources()), (1, 1));
    assert_eq!(domain_skill_names(&engine, &bob).await, names(&[]));

    set_provisioning(&sandbox, Some("ask"));
    engine
        .sync_paths("harbor", vec!["MANIFEST.md".to_string()])
        .await
        .unwrap();
    assert_eq!(
        domain_skill_names(&engine, &user("ada", false)).await,
        names(&[])
    );
    assert_eq!((member.resources(), owner.resources()), (2, 2));
    assert_eq!(domain_skill_names(&engine, &bob).await, names(&[]));
    assert_eq!(status_of(&engine, &bob).await, "denied");
    assert_eq!(decided.resources(), 0, "bob's list never moved");
    sandbox.finish();
}

/// The same through `configure`, which is how an agent or a manager in Fluid
/// turns it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_key_turned_through_configure_is_announced() {
    use crystalline_service::engine::PolicyEdit;
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = Arc::new(served_harbor(&sandbox, None).await);
    // The daemon starts this watch with the first subscription.
    Engine::watch_skill_changes(&engine);
    let sink = Arc::new(CountingSink::default());
    let _s = engine
        .register_list_sink(sink.clone(), Scope::Unrestricted)
        .await;
    let set = |value: &str| PolicyEdit::Set {
        key: "provisioning".to_string(),
        value: value.to_string(),
    };
    engine
        .edit_manifest_policies("harbor", &[set("allow")], &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(status_of(&engine, &Scope::Unrestricted).await, "default");
    for _ in 0..200 {
        if sink.resources() > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(sink.resources(), 1);
    let err = engine
        .edit_manifest_policies("harbor", &[set("force")], &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Invalid(_)), "{err}");
    sandbox.finish();
}

/// A run acts for nobody who could answer, and a run never takes a
/// provisioning decision, so it cannot take one for everybody either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_cannot_turn_the_key_by_any_write() {
    use crystalline_service::engine::PolicyEdit;
    use crystalline_service::read_limit::{Limit, within};
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = served_harbor(&sandbox, None).await;
    let path = sandbox.harbor_dir.join("MANIFEST.md");
    let before = std::fs::read_to_string(&path).unwrap();
    let edits = [PolicyEdit::Set {
        key: "provisioning".to_string(),
        value: "allow".to_string(),
    }];
    for limit in [
        Limit {
            unattended: true,
            ..Default::default()
        },
        Limit {
            writes: Some(vec!["harbor".to_string()]),
            ..Default::default()
        },
    ] {
        let err = within(
            Some(limit.clone()),
            engine.edit_manifest_policies("harbor", &edits, &Scope::Unrestricted),
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("a run cannot change `provisioning`"),
            "{err}"
        );
        let text = before.replacen("title: harbor\n", "title: harbor\nprovisioning: allow\n", 1);
        let err = within(
            Some(limit.clone()),
            engine.refuse_policy_changes("harbor", &text, &Scope::Unrestricted),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, EngineError::Forbidden(_)), "{err}");
        // The text edit has a gate of its own.
        let edit = crystalline_service::params::EditParams {
            identifier: "manifest".into(),
            domain: "harbor".into(),
            operation: "find_replace".into(),
            find_text: Some("title: harbor\n".into()),
            content: Some("title: harbor\nprovisioning: allow\n".into()),
            ..Default::default()
        };
        let err = within(
            Some(limit.clone()),
            engine.edit_engram_as(&edit, None, &Scope::Unrestricted),
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("a run cannot change `provisioning`"),
            "{err}"
        );
        // A text that leaves the key alone is the run's to write.
        within(
            Some(limit),
            engine.refuse_policy_changes("harbor", &before, &Scope::Unrestricted),
        )
        .await
        .unwrap();
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    sandbox.finish();
}

/// In review mode the main version decides: a draft that allows changes
/// nothing for anybody, its author included, until it is on disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_draft_manifest_that_allows_changes_nothing() {
    use crystalline_service::engine::PolicyEdit;
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    write(
        &sandbox.harbor_dir,
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\ndescription: Reads the harbor's tide tables.\n---\n\nTides.\n",
    );
    let mut cfg = config_with_harbor(&sandbox.harbor_dir);
    cfg.domains.get_mut("harbor").unwrap().review =
        Some(crystalline_core::config::ReviewMode::Overlay);
    let engine = engine_at(&sandbox.config_path, cfg, false)
        .await
        .with_state_dir(sandbox.work.path().join("engine-state"));
    engine.sync(None).await.unwrap();
    let out = engine
        .edit_manifest_policies(
            "harbor",
            &[PolicyEdit::Set {
                key: "provisioning".to_string(),
                value: "allow".to_string(),
            }],
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    assert_eq!(out["draft"], true, "{out}");
    assert_eq!(status_of(&engine, &Scope::Unrestricted).await, "undecided");
    assert_eq!(
        domain_skill_names(&engine, &Scope::Unrestricted).await,
        names(&[])
    );
    // What a merge and the next pull bring to disk.
    set_provisioning(&sandbox, Some("allow"));
    assert_eq!(status_of(&engine, &Scope::Unrestricted).await, "default");
    assert_eq!(
        domain_skill_names(&engine, &Scope::Unrestricted).await,
        names(&["tide-tables"])
    );
    sandbox.finish();
}

/// A domain the environment defines runs on the default too. The machine
/// cannot record a decision there, so its refusal says what decides; a
/// member can, as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_env_domain_on_its_default_says_why_the_machine_cannot_decide() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    set_provisioning(&sandbox, Some("allow"));
    write(
        &sandbox.harbor_dir,
        "skills/tide-tables/SKILL.md",
        "---\nname: tide-tables\ndescription: Reads the harbor's tide tables.\n---\n\nTides.\n",
    );
    let overlay = EnvOverlay::from_vars(vec![(
        "CRYSTALLINE_DOMAIN_HARBOR".to_string(),
        sandbox.harbor_dir.display().to_string(),
    )])
    .unwrap();
    let engine = engine_at(&sandbox.config_path, GlobalConfig::default(), false)
        .await
        .with_env_overlay(overlay);
    engine.sync(None).await.unwrap();
    let (_auth, _access) = accounts(&sandbox, &engine).await;
    assert_eq!(status_of(&engine, &Scope::Unrestricted).await, "default");
    let err = engine
        .provision(&deny("harbor"), &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "domain 'harbor' is defined by the environment variable CRYSTALLINE_DOMAIN_HARBOR; unset it to manage this domain in the config file. Until then the domain's MANIFEST decides what this machine gets: it says `provisioning: allow`"
    );
    set_provisioning(&sandbox, None);
    let err = engine
        .provision(&deny("harbor"), &Scope::Unrestricted)
        .await
        .unwrap_err();
    assert!(err.to_string().ends_with("in the config file"), "{err}");

    set_provisioning(&sandbox, Some("allow"));
    let ada = user("ada", false);
    assert_eq!(
        domain_skill_names(&engine, &ada).await,
        names(&["tide-tables"])
    );
    engine.provision(&deny("harbor"), &ada).await.unwrap();
    assert_eq!(domain_skill_names(&engine, &ada).await, names(&[]));
    sandbox.finish();
}

/// A broken MANIFEST allows nothing, and a virtual domain has no MANIFEST on
/// disk to allow anything, whatever its engrams say.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_manifest_and_a_virtual_domain_set_no_default() {
    let _guard = HOME_LOCK.lock().await;
    let sandbox = Sandbox::new();
    let engine = default_harbor(&sandbox).await;
    assert_eq!(status_of(&engine, &Scope::Unrestricted).await, "default");
    for value in ["force", "Allow"] {
        set_provisioning(&sandbox, Some(value));
        assert_eq!(status_of(&engine, &Scope::Unrestricted).await, "undecided");
        assert_eq!(
            domain_skill_names(&engine, &Scope::Unrestricted).await,
            names(&[])
        );
    }
    let mut cfg = GlobalConfig::default();
    cfg.domains
        .insert("notes".to_string(), DomainEntry::virtual_domain());
    let engine = engine_at(&sandbox.config_path, cfg, false).await;
    let status = engine
        .provision(&ProvisionAction::Status, &Scope::Unrestricted)
        .await
        .unwrap();
    assert_eq!(status_decision(&status, "notes"), "undecided", "{status}");
    sandbox.finish();
}

/// Every change to a domain on its default, with no decision stored: each
/// starts from everything allowed and stores only shapes 0.38.0 knows.
#[test]
fn every_change_starts_from_the_default() {
    use crystalline_service::engine::{
        SelectionChange, decision_listing, domain_default_allows, set_domain_provision,
    };
    let dir = tempfile::tempdir().unwrap();
    write_harbor(dir.path());
    write_optional_skill(dir.path());
    let manifest = dir.path().join("MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        text.replacen("title: harbor\n", "title: harbor\nprovisioning: allow\n", 1),
    )
    .unwrap();
    let required = ["skills/tide-tables"];
    let optional = ["skills/storm-charts"];
    let map = |except: &[&str], also: &[&str]| Provision::All {
        except: strings(except),
        also: strings(also),
    };
    for (change, given, expected, note) in [
        (SelectionChange::Allow, &[][..], Provision::all(), None),
        (SelectionChange::Deny, &[][..], Provision::Deny, None),
        (
            SelectionChange::Skip,
            &required[..],
            map(&required, &[]),
            None,
        ),
        (
            SelectionChange::Take,
            &optional[..],
            map(&[], &optional),
            None,
        ),
        (
            SelectionChange::Take,
            &required[..],
            Provision::all(),
            Some("`skills/tide-tables` is already on"),
        ),
    ] {
        let mut file = config_with_harbor(dir.path());
        let entry = file.domains["harbor"].clone();
        assert!(domain_default_allows(&entry));
        let listing = decision_listing("harbor", Some(&entry), change);
        let outcome =
            set_domain_provision(&mut file, "harbor", change, &strings(given), &listing, true)
                .unwrap();
        assert_eq!(
            file.domains["harbor"].provision,
            Some(expected),
            "{change:?} {given:?}"
        );
        assert_eq!(outcome.notes.first().map(String::as_str), note);
    }
}

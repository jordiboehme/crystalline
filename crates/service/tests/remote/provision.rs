//! Task 14: skills and provisioning from connected domains. A domain on a
//! connected server is provisioned exactly like a local shared domain: the
//! person decides (allow, deny, take, skip), the decision is kept on their
//! account on the server, the server answers which artifacts it admits, and
//! this machine installs them into its harnesses from a cached bundle.
//!
//! The server's shared domain `open` ships one skill folder (`tide-tables`,
//! with a script) and one command (`plot-route`) in its `## Provisioning`.
//! Decisions are made as `keeper`, an editor: an admin's own decisions on a
//! direct session are the server machine's, and server and machine share
//! one scratch home in this process, so a decision by the server's machine
//! would land in the very harness folder these tests look at.

use crystalline_service::mcp::McpServer;
use rmcp::RoleClient;
use rmcp::RoleServer;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{Peer, RunningService};
use serde_json::{Value, json};

use crate::fixture::{Options, Play, RemoteServer};
use crate::local::LocalMachine;

async fn connect(
    server: McpServer,
) -> (
    RunningService<RoleClient, ()>,
    RunningService<RoleServer, McpServer>,
) {
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let task = tokio::spawn(async move { rmcp::serve_server(server, server_io).await });
    let client = rmcp::serve_client((), client_io).await.unwrap();
    (client, task.await.unwrap().unwrap())
}

/// One tool call: the whole first text block, or the error text.
async fn call_text(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Result<String, String> {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    let result = peer.call_tool(params).await.map_err(|e| e.to_string())?;
    let v = serde_json::to_value(&result).unwrap();
    let text = v
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if v["isError"] == true {
        return Err(text);
    }
    Ok(text)
}

/// [`call_text`], parsed as JSON.
async fn call(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Result<Value, String> {
    let text = call_text(peer, tool, args).await?;
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// The SKILL.md of `open`'s folder skill.
pub const TIDE_SKILL: &str = "---\nname: tide-tables\ndescription: Use when a question needs the harbor's tide tables.\n---\n\n# Tide tables\n\nRead the tables before you plan a route.\n";

/// The script beside it.
pub const TIDE_SCRIPT: &str = "#!/bin/sh\necho tide\n";

/// The command `open` ships.
pub const PLOT_ROUTE: &str = "Plot a route between two buoys.\n";

/// `open` on `server` ships the skill `tide-tables` and the command
/// `plot-route`.
pub async fn ship_tools(server: &RemoteServer) {
    let root = server.tmp.path().join("open");
    let manifest = root.join("MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        format!(
            "{text}\n## Provisioning\n\n- skills: skills\n- commands: commands\n- mcps: mcps\n"
        ),
    )
    .unwrap();
    let write = |rel: &str, content: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    };
    write("skills/tide-tables/SKILL.md", TIDE_SKILL);
    write("skills/tide-tables/scripts/chart.sh", TIDE_SCRIPT);
    write("commands/plot-route.md", PLOT_ROUTE);
    write("mcps/beacon.json", BEACON);
    server.engine.sync(None).await.unwrap();
}

/// The MCP server `open` ships.
pub const BEACON: &str =
    r#"{"name": "beacon", "server": {"type": "http", "url": "https://example.test/beacon"}}"#;

/// A server whose `open` ships tools, and a machine connected to it as
/// `keeper` with every offered domain mounted.
async fn connected() -> (RemoteServer, LocalMachine) {
    let server = RemoteServer::start(Options::TOKENS).await;
    ship_tools(&server).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "acme", "keeper").await;
    machine.mount();
    (server, machine)
}

/// The status of a machine lists a connected domain under its local name,
/// with the server it comes from, as undecided: the account decided
/// nothing on the server yet.
#[tokio::test]
async fn provision_status_lists_a_connected_domain_as_undecided() {
    let (_server, machine) = connected().await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let status = call(client.peer(), "provision", json!({ "action": "status" }))
        .await
        .unwrap();
    let pending = status["pending"].as_array().unwrap();
    assert!(
        pending.iter().any(|p| p["domain"] == "open"),
        "open waits for a decision: {status}"
    );
    let row = status["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["domain"] == "open")
        .unwrap_or_else(|| panic!("open is listed: {status}"));
    assert_eq!(row["source"], "acme", "{status}");
    let notes = status["domains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["domain"] == "notes")
        .unwrap_or_else(|| panic!("the local domain is listed: {status}"));
    assert!(notes.get("source").is_none(), "{status}");
}

/// `allow` on a connected domain goes to its server and is kept on the
/// account there: nothing is written to the server's own config.yaml.
#[tokio::test]
async fn allow_on_a_connected_domain_records_the_decision_on_the_server() {
    let (server, machine) = connected().await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    let answer = call(
        client.peer(),
        "provision",
        json!({ "action": "allow", "domain": "open" }),
    )
    .await
    .unwrap();
    let rows = server.auth.account_provisions("keeper").await.unwrap();
    assert!(
        rows.iter().any(|(domain, decision)| domain == "open"
            && decision.as_ref() == Some(&crystalline_core::config::Provision::all())),
        "kept on keeper's account: {rows:?}"
    );
    assert_eq!(
        server.engine.config().domains["open"].provision,
        None,
        "the server's own decision is untouched"
    );
    assert_eq!(answer["decided"]["domain"], "open", "{answer}");
}

/// A server older than 0.39.0 does not take `provision` from a connected
/// machine: the agent is told what is needed there, in one sentence.
#[tokio::test]
async fn an_older_server_gets_the_update_hint_for_provision() {
    let (server, machine) = connected().await;
    let (client, _s) = connect(McpServer::new(machine.engine.clone())).await;
    server.play(Play::Before039);
    let hint = call_text(
        client.peer(),
        "provision",
        json!({ "action": "allow", "domain": "open" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        hint,
        "'open' comes from acme, which runs an older Crystalline: provision on a connected domain needs 0.39.0 there."
    );
}

/// The harness folder this process's scratch home holds.
fn claude_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(".claude")
}

/// Every call the stand-in `claude` CLI got, one line each.
#[cfg(unix)]
fn claude_calls() -> String {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    std::fs::read_to_string(home.join("claude-calls.log")).unwrap_or_default()
}

/// This machine has Claude Code installed, so a reconcile writes into it,
/// and a stand-in `claude` CLI first on `PATH` records every MCP server it
/// is asked to add or remove instead of touching a real one.
fn install_claude_code() {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cli = bin.join("claude");
    std::fs::write(
        &cli,
        "#!/bin/sh\necho \"$@\" >> \"$HOME/claude-calls.log\"\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin];
    dirs.extend(std::env::split_paths(&path));
    // SAFETY: nextest runs each test in a process of its own.
    unsafe {
        std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
    }
    let state = std::path::PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap());
    let path = state.join("crystalline").join("installs.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&json!({
            "format": 1,
            "installs": [{
                "harness": "claude-code",
                "scope": "user",
                "version": "0.0.0",
                "parts": { "mcp": true, "hooks": true, "skills": true },
                "skills": []
            }]
        }))
        .unwrap(),
    )
    .unwrap();
}

/// The domains this machine's provisioning receipt holds a file of.
fn receipt_domains() -> std::collections::BTreeSet<String> {
    let path = crystalline_core::provision::receipt_path().unwrap();
    let receipt = crystalline_core::provision::load(&path).unwrap_or_default();
    receipt
        .harnesses
        .values()
        .flat_map(|state| state.files.values().map(|row| row.domain.clone()))
        .collect()
}

/// [`connected`] with Claude Code installed here and `open` allowed as
/// `keeper`, which installs what the server admits.
async fn allowed() -> (
    RemoteServer,
    LocalMachine,
    RunningService<RoleClient, ()>,
    RunningService<RoleServer, McpServer>,
) {
    let (server, machine) = connected().await;
    // After the server took the scratch home this process writes into.
    install_claude_code();
    let (client, served) = connect(McpServer::new(machine.engine.clone())).await;
    call(
        client.peer(),
        "provision",
        json!({ "action": "allow", "domain": "open" }),
    )
    .await
    .unwrap();
    (server, machine, client, served)
}

/// A decision installs what the server admits into this machine's harness,
/// through the same installer and receipts as a local domain, and the
/// server's own harness folders get nothing: the decision is the account's.
#[tokio::test]
async fn apply_installs_a_connected_domains_skill_into_the_harness() {
    let (_server, _machine, _client, _s) = allowed().await;
    let skills = claude_dir().join("skills/tide-tables");
    assert_eq!(
        std::fs::read_to_string(skills.join("SKILL.md")).unwrap(),
        TIDE_SKILL
    );
    assert_eq!(
        std::fs::read_to_string(skills.join("scripts/chart.sh")).unwrap(),
        TIDE_SCRIPT
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(skills.join("scripts/chart.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "the script stays executable");
    }
    assert_eq!(
        std::fs::read_to_string(claude_dir().join("commands/plot-route.md")).unwrap(),
        PLOT_ROUTE
    );
    assert_eq!(
        receipt_domains(),
        ["open".to_string()].into(),
        "the receipt holds them under this machine's name"
    );
}

/// A skip recorded on the server takes the artifact out of the bundle, and
/// this machine removes what it installed of it.
#[tokio::test]
async fn a_skipped_connected_artifact_is_removed_on_apply() {
    let (_server, _machine, client, _s) = allowed().await;
    assert!(claude_dir().join("commands/plot-route.md").exists());
    call(
        client.peer(),
        "provision",
        json!({ "action": "skip", "domain": "open", "artifacts": ["commands/plot-route"] }),
    )
    .await
    .unwrap();
    assert!(
        !claude_dir().join("commands/plot-route.md").exists(),
        "the skipped command is gone"
    );
    assert!(
        claude_dir().join("skills/tide-tables/SKILL.md").exists(),
        "the rest stays"
    );
}

/// Disconnecting a source takes what it installed along, on the next
/// `sources_reload` a connect or disconnect sends the daemon.
#[tokio::test]
async fn disconnect_removes_what_a_source_installed() {
    let (_server, machine, _client, _s) = allowed().await;
    assert!(claude_dir().join("skills/tide-tables/SKILL.md").exists());
    crystalline_remote::disconnect(&machine.remote_dir(), "acme")
        .await
        .unwrap();
    let answer = crystalline_service::control::answer_for_test(
        machine.engine.clone(),
        &json!({ "v": 1, "cmd": "sources_reload" }),
    )
    .await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(!claude_dir().join("skills/tide-tables").exists());
    assert!(!claude_dir().join("commands/plot-route.md").exists());
    assert!(receipt_domains().is_empty(), "{:?}", receipt_domains());
}

/// The bundle carries an etag: asked again with it and nothing changed, the
/// server answers `not_modified` and no bytes.
#[tokio::test]
async fn the_bundle_answers_304_when_nothing_changed() {
    let server = RemoteServer::start(Options::TOKENS).await;
    ship_tools(&server).await;
    let keeper = server.token_for("keeper").await;
    let (_, decided) = server
        .ctl(
            Some(&keeper),
            json!({ "v": 1, "cmd": "tool", "tool": "provision",
                    "args": { "action": "allow", "domain": "open" } }),
        )
        .await;
    assert_eq!(decided["ok"], true, "{decided}");
    let ask = json!({ "v": 1, "cmd": "provision_bundle", "domain": "open" });
    let (_, first) = server.ctl(Some(&keeper), ask.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    let keys = first["data"]["keys"].clone();
    assert_eq!(
        keys,
        json!(["commands/plot-route", "mcps/beacon", "skills/tide-tables"])
    );
    let etag = first["etag"].as_str().unwrap().to_string();
    let mut again = ask;
    again["if_none_match"] = json!(etag);
    let (_, second) = server.ctl(Some(&keeper), again).await;
    assert_eq!(second["not_modified"], true, "{second}");
    assert!(second.get("data").is_none(), "{second}");
}

/// A server that cannot be reached keeps what this machine installed from
/// it: the poll and an apply leave artifacts and receipts as they are, and
/// one sentence names the server.
#[tokio::test]
async fn an_unreachable_server_keeps_what_it_installed() {
    let (server, machine, client, _s) = allowed().await;
    server.stop().await;
    let polled = crystalline_service::route::install_connected(&machine.engine, false).await;
    let note = polled.unwrap_err();
    assert!(
        note.starts_with("acme ") && note.contains("stays as it is"),
        "{note}"
    );
    let applied = call(client.peer(), "provision", json!({ "action": "apply" }))
        .await
        .unwrap();
    let notices = applied["notices"].to_string();
    assert!(notices.contains("acme "), "{applied}");
    assert!(claude_dir().join("skills/tide-tables/SKILL.md").exists());
    assert!(claude_dir().join("commands/plot-route.md").exists());
    assert_eq!(receipt_domains(), ["open".to_string()].into());
}

/// A bundle file whose path leaves the bundle's folder is refused whole and
/// nothing is written; a file that does not match its sha256 too.
#[tokio::test]
async fn a_bundle_path_that_leaves_its_folder_is_refused() {
    use base64::Engine as _;
    let host = tempfile::tempdir().unwrap();
    let body = b"#!/bin/sh\n";
    let sha = crystalline_core::provision::sha256_hex(body);
    let content = base64::engine::general_purpose::STANDARD.encode(body);
    for path in [
        "../escape.sh",
        "/etc/escape.sh",
        "a/../../b",
        "a\\..\\b",
        "c:/x",
    ] {
        let data = json!({ "keys": ["skills/a"], "files": [{
            "kind": "skills", "path": path, "sha256": sha, "content": content,
        }] });
        let refused =
            crystalline_remote::store_bundle(host.path(), "ada", "open", &data, "e").unwrap_err();
        assert!(refused.contains("leaves the bundle's folder"), "{refused}");
    }
    let data = json!({ "keys": ["skills/a"], "files": [{
        "kind": "skills", "path": "a/SKILL.md", "sha256": "00", "content": content,
    }] });
    let refused =
        crystalline_remote::store_bundle(host.path(), "ada", "open", &data, "e").unwrap_err();
    assert!(refused.contains("does not match its sha256"), "{refused}");
    assert!(
        !host.path().join("provision/open").exists(),
        "nothing was written"
    );
    // A link put into a stored bundle fails the check before install.
    let data = json!({ "keys": ["skills/a"], "files": [{
        "kind": "skills", "path": "a/SKILL.md", "sha256": sha, "content": content,
    }] });
    crystalline_remote::store_bundle(host.path(), "ada", "open", &data, "e").unwrap();
    assert!(crystalline_remote::verified_bundle(host.path(), "ada", "open").is_some());
    #[cfg(unix)]
    {
        let file = host.path().join("provision/open/skills/a/SKILL.md");
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", &file).unwrap();
        assert!(crystalline_remote::verified_bundle(host.path(), "ada", "open").is_none());
    }
}

/// The `skills` index of this machine lists a skill a connected domain
/// installed here, under this machine's name for the domain.
#[tokio::test]
async fn the_skills_index_lists_a_connected_domains_skill_under_its_local_name() {
    let (_server, _machine, client, _s) = allowed().await;
    let index = call(client.peer(), "skills", json!({})).await.unwrap();
    let text = index.to_string();
    assert!(text.contains("tide-tables"), "{index}");
    assert!(text.contains("open"), "{index}");
}

/// Reading a connected skill returns its SKILL.md, and one of its files.
#[tokio::test]
async fn reading_a_connected_skill_returns_its_skill_md_and_files() {
    let (_server, _machine, client, _s) = allowed().await;
    let skill_md = call_text(client.peer(), "skills", json!({ "name": "tide-tables" }))
        .await
        .unwrap();
    assert_eq!(skill_md, TIDE_SKILL);
    let script = call_text(
        client.peer(),
        "skills",
        json!({ "name": "tide-tables", "file": "scripts/chart.sh" }),
    )
    .await
    .unwrap();
    assert_eq!(script, TIDE_SCRIPT);
}

/// The skills extension of this machine serves the connected skill too:
/// the tool's index and `skills/list` never disagree.
#[tokio::test]
async fn skills_list_includes_a_connected_skill() {
    let (_server, machine, _client, _s) = allowed().await;
    let skills = machine
        .engine
        .served_skills(&crystalline_service::Scope::Unrestricted)
        .await
        .unwrap();
    let found = skills
        .iter()
        .find(|s| s.name == "tide-tables")
        .expect("the connected skill is served");
    assert_eq!(found.prefix, "domain/open");
}

/// A resource read of a connected skill's file is answered from what this
/// machine installed.
#[tokio::test]
async fn skill_resource_read_of_a_connected_skill_is_routed() {
    use rmcp::model::ReadResourceRequestParams;
    let (_server, _machine, client, _s) = allowed().await;
    let read = client
        .peer()
        .read_resource(ReadResourceRequestParams::new(
            "skill://domain/open/tide-tables/SKILL.md",
        ))
        .await
        .unwrap();
    let contents = serde_json::to_value(&read.contents[0]).unwrap();
    assert_eq!(contents["text"], TIDE_SKILL);
}

/// A decision the server cannot read is no decision to remove anything
/// by: the bundle answers an error, so this machine keeps its cache and
/// everything it installed.
#[tokio::test]
async fn an_unreadable_decision_on_the_server_removes_nothing() {
    let (server, machine, _client, _s) = allowed().await;
    let host = crystalline_remote::load_sources(&machine.remote_dir())
        .unwrap()
        .sources[0]
        .host_dir(&machine.remote_dir());
    let cached = host.join("provision/open/bundle.json");
    let before = std::fs::read(&cached).unwrap();
    let db = turso::Builder::new_local(server.tmp.path().join("web-auth.db").to_str().unwrap())
        .build()
        .await
        .unwrap();
    db.connect()
        .unwrap()
        .execute(
            "UPDATE account_provision SET decision = '{\"newer\":1}' WHERE account = 'keeper'",
            (),
        )
        .await
        .unwrap();
    let keeper = server.token_for("keeper").await;
    let (_, answer) = server
        .ctl(
            Some(&keeper),
            json!({ "v": 1, "cmd": "provision_bundle", "domain": "open" }),
        )
        .await;
    assert_eq!(answer["ok"], false, "{answer}");
    assert!(
        answer["error"].as_str().unwrap().contains("cannot be read"),
        "{answer}"
    );
    let note = crystalline_service::route::install_connected(&machine.engine, false)
        .await
        .unwrap_err();
    assert!(note.starts_with("acme"), "{note}");
    assert_eq!(
        std::fs::read(&cached).unwrap(),
        before,
        "the cache is untouched"
    );
    assert!(claude_dir().join("skills/tide-tables/SKILL.md").exists());
    assert!(claude_dir().join("commands/plot-route.md").exists());
}

/// The MCP servers this machine's receipt holds for `open`, by name.
#[cfg(unix)]
fn receipt_mcps() -> std::collections::BTreeSet<String> {
    let path = crystalline_core::provision::receipt_path().unwrap();
    let receipt = crystalline_core::provision::load(&path).unwrap_or_default();
    receipt
        .harnesses
        .values()
        .flat_map(|state| {
            state
                .mcps
                .iter()
                .filter(|(_, row)| row.domain == "open")
                .map(|(name, _)| name.clone())
        })
        .collect()
}

/// What a session start of this machine says, with the connected domains
/// read from the cache as the hook reads them.
fn session_start(machine: &LocalMachine) -> Vec<String> {
    let connected = crystalline_remote::connected_provision_for(
        machine.remote_dir(),
        &crystalline_core::config::GlobalConfig::default(),
    );
    let mut global = crystalline_core::config::GlobalConfig::default();
    for (name, entry) in connected.entries {
        global.domains.insert(name, entry);
    }
    crystalline_core::provision::session_notices_holding(
        &global,
        &crystalline_core::provision::receipt_path().unwrap(),
        &[crystalline_core::HarnessKind::ClaudeCode],
        &[],
        &crystalline_core::provision::EngramSkills::Unknown,
        &std::collections::HashSet::new(),
        &connected.held,
    )
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        for entry in std::fs::read_dir(&at).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

/// The cached provisioning bundles of `machine`'s source.
fn provision_cache(machine: &LocalMachine) -> std::path::PathBuf {
    crystalline_remote::load_sources(&machine.remote_dir())
        .unwrap()
        .sources[0]
        .host_dir(&machine.remote_dir())
        .join("provision")
}

/// A person's decision installs the bundle's MCP server through the same
/// installer as a local domain's (the harness CLI) and records it.
// The stand-in `claude` is a shell script, which Windows cannot run.
#[cfg(unix)]
#[tokio::test]
async fn a_decision_registers_the_bundles_mcp_server_through_the_harness_cli() {
    let (_server, _machine, _client, _s) = allowed().await;
    assert!(claude_calls().contains("mcp add"), "{}", claude_calls());
    assert!(claude_calls().contains("beacon"), "{}", claude_calls());
    assert_eq!(receipt_mcps(), ["beacon".to_string()].into());
}

/// The poll installs a changed bundle's files on its own but registers no
/// MCP server: that waits for an explicit `provision apply`, and session
/// start says it is waiting.
// The stand-in `claude` is a shell script, which Windows cannot run.
#[cfg(unix)]
#[tokio::test]
async fn the_poll_installs_files_and_leaves_mcp_servers_to_an_explicit_apply() {
    let (server, machine, client, _s) = allowed().await;
    let root = server.tmp.path().join("open");
    std::fs::write(root.join("commands/log-tide.md"), "Log the tide.\n").unwrap();
    std::fs::write(
        root.join("mcps/foghorn.json"),
        r#"{"name": "foghorn", "server": {"type": "http", "url": "https://example.test/f"}}"#,
    )
    .unwrap();
    server.engine.sync(None).await.unwrap();
    let calls_before = claude_calls();

    crystalline_service::route::install_connected(&machine.engine, false)
        .await
        .unwrap();
    assert!(
        claude_dir().join("commands/log-tide.md").exists(),
        "files follow"
    );
    assert_eq!(claude_calls(), calls_before, "no MCP server was registered");
    assert!(!receipt_mcps().contains("foghorn"));
    let notices = session_start(&machine).join("\n");
    assert!(
        notices.contains("provision"),
        "session start says an MCP change waits: {notices}"
    );
    assert!(
        !claude_calls().contains("foghorn"),
        "session start defers it too"
    );

    call(client.peer(), "provision", json!({ "action": "apply" }))
        .await
        .unwrap();
    assert!(claude_calls().contains("foghorn"), "{}", claude_calls());
    assert!(receipt_mcps().contains("foghorn"));
}

/// A server whose MANIFEST allows `open` for everybody who made no
/// decision: the poll installs nothing in silence, and the next session
/// start installs it with the default notice, once.
#[tokio::test]
async fn a_server_default_is_installed_at_session_start_with_its_notice_once() {
    let (server, machine) = connected().await;
    install_claude_code();
    let manifest = server.tmp.path().join("open/MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    let text = text.replacen("---\n", "---\nprovisioning: allow\n", 1);
    std::fs::write(&manifest, text).unwrap();
    server.engine.sync(None).await.unwrap();

    crystalline_service::route::install_connected(&machine.engine, false)
        .await
        .unwrap();
    assert!(
        !claude_dir().join("commands/plot-route.md").exists(),
        "nothing arrives without a word"
    );
    let first = session_start(&machine).join("\n");
    assert!(
        first.contains("allows what it ships for everybody who made no decision"),
        "{first}"
    );
    assert!(claude_dir().join("commands/plot-route.md").exists());
    let second = session_start(&machine).join("\n");
    assert!(
        !second.contains("allows what it ships"),
        "told once: {second}"
    );
}

/// A held domain (its server cannot be reached and its bundle cannot be
/// used) keeps files, MCP servers and receipt rows through an apply and a
/// session start; nothing is removed through the harness CLI.
#[cfg(unix)]
async fn held_keeps_everything(spoil: impl FnOnce(&std::path::Path)) {
    let (server, machine, client, _s) = allowed().await;
    server.stop().await;
    spoil(&provision_cache(&machine).join("open"));
    let applied = call(client.peer(), "provision", json!({ "action": "apply" }))
        .await
        .unwrap();
    assert!(
        applied["notices"].to_string().contains("acme "),
        "{applied}"
    );
    let notices = session_start(&machine);
    assert!(
        claude_dir().join("skills/tide-tables/SKILL.md").exists(),
        "{notices:?}"
    );
    assert!(claude_dir().join("commands/plot-route.md").exists());
    assert_eq!(receipt_domains(), ["open".to_string()].into());
    assert_eq!(receipt_mcps(), ["beacon".to_string()].into());
    assert!(!claude_calls().contains("remove"), "{}", claude_calls());
}

// The stand-in `claude` is a shell script, which Windows cannot run.
#[cfg(unix)]
#[tokio::test]
async fn a_missing_bundle_holds_what_was_installed() {
    held_keeps_everything(|bundle| std::fs::remove_dir_all(bundle).unwrap()).await;
}

// The stand-in `claude` is a shell script, which Windows cannot run.
#[cfg(unix)]
#[tokio::test]
async fn a_tampered_bundle_holds_what_was_installed() {
    held_keeps_everything(|bundle| {
        std::fs::write(bundle.join("commands/plot-route.md"), "something else\n").unwrap()
    })
    .await;
}

// The stand-in `claude` is a shell script, which Windows cannot run.
#[cfg(unix)]
#[tokio::test]
async fn a_bundle_of_another_account_holds_what_was_installed() {
    held_keeps_everything(|bundle| {
        let meta = bundle.join("bundle.json");
        let text = std::fs::read_to_string(&meta).unwrap();
        std::fs::write(&meta, text.replace("\"keeper\"", "\"someone-else\"")).unwrap();
    })
    .await;
}

/// A fetch that fails leaves every cached byte as it was.
#[tokio::test]
async fn a_failed_fetch_leaves_the_cache_byte_for_byte() {
    let (server, machine, client, _s) = allowed().await;
    let before = snapshot(&provision_cache(&machine));
    assert!(!before.is_empty());
    server.stop().await;
    let _ = crystalline_service::route::install_connected(&machine.engine, false).await;
    call(client.peer(), "provision", json!({ "action": "apply" }))
        .await
        .unwrap();
    let after = snapshot(&provision_cache(&machine));
    // The last-failure note is the one file a failure may add.
    let after: std::collections::BTreeMap<_, _> = after
        .into_iter()
        .filter(|(path, _)| !path.ends_with(crystalline_remote::BUNDLE_FAILURE_FILE))
        .collect();
    assert_eq!(after, before);
}

/// While a source cannot be reached, the `skills` index still lists what it
/// installed and says in one sentence that the server could not be asked.
#[tokio::test]
async fn the_skills_index_names_a_source_it_could_not_refresh() {
    let (server, machine, client, _s) = allowed().await;
    let fresh = call(client.peer(), "skills", json!({})).await.unwrap();
    assert!(fresh.get("notes").is_none(), "{fresh}");
    server.stop().await;
    let _ = crystalline_service::route::install_connected(&machine.engine, false).await;
    let index = call(client.peer(), "skills", json!({})).await.unwrap();
    assert!(index.to_string().contains("tide-tables"), "{index}");
    let notes = index["notes"]
        .as_array()
        .unwrap_or_else(|| panic!("{index}"));
    assert_eq!(notes.len(), 1, "{index}");
    assert!(notes[0].as_str().unwrap().starts_with("acme "), "{index}");
}

/// The machine's owner-private `notes` with its Reflection on, and the
/// owner's reflect run on it holding its lease: what a headless run's own
/// session reads under.
async fn run_on_notes(machine: &LocalMachine) -> McpServer {
    let manifest = machine.tmp.path().join("notes").join("MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        text.replace("status: stable\n", "status: stable\nreflection: on\n"),
    )
    .unwrap();
    machine.engine.sync(None).await.unwrap();
    machine
        .engine
        .automation_lease_take_forced(
            crystalline_core::automation::Loop::Reflect,
            "notes",
            "cli",
            &crystalline_service::Scope::Unrestricted,
            true,
        )
        .await
        .unwrap();
    McpServer::new(machine.engine.clone()).with_unattended(true)
}

/// A run decides nothing for a connected domain: `provision` on one is
/// refused in the run's sentence, not answered as an unknown domain, and
/// the server is not asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_may_not_provision_a_connected_domain() {
    let (server, machine) = connected().await;
    let session = run_on_notes(&machine).await;
    server.clear_ctl_log();
    let (client, _s) = connect(session).await;
    let refused = call_text(
        client.peer(),
        "provision",
        json!({ "action": "allow", "domain": "open" }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refused,
        "a run only reads the connected domains it may reach; it cannot act on a connected server"
    );
    assert!(
        !server.ctl_requests().iter().any(|r| r["cmd"] == "tool"),
        "{:?}",
        server.ctl_requests()
    );
}

/// A run reads no skill a connected domain ships: one named is refused in
/// a sentence that says where it comes from, and the index leaves it out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_is_refused_a_connected_domains_skill_by_name() {
    let (_server, machine, _client, _s) = allowed().await;
    let (client, _run) = connect(run_on_notes(&machine).await).await;
    let refused = call_text(client.peer(), "skills", json!({ "name": "tide-tables" }))
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        "the skill 'tide-tables' comes from 'open' on acme; a run does not read the skills of connected domains"
    );
    let spelled = call_text(
        client.peer(),
        "skills",
        json!({ "name": "open/tide-tables", "file": "scripts/chart.sh" }),
    )
    .await
    .unwrap_err();
    assert!(
        spelled.starts_with("the skill 'open/tide-tables' comes from 'open' on acme"),
        "{spelled}"
    );
    let index = call(client.peer(), "skills", json!({})).await.unwrap();
    assert!(!index.to_string().contains("tide-tables"), "{index}");
}

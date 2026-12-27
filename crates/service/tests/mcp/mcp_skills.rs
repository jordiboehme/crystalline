//! In-process rmcp duplex tests for the skill-serving surface: the `skills`
//! tool, the `skill://` resources and the onboarding and connector prompts.
//!
//! Same harness shape as `mcp_tools.rs` (a `tokio::io::duplex` pair driving
//! the real `McpServer` over JSON-RPC), narrowed to what a remote client that
//! never runs the CLI can read, and to the one `skills.serve` gate all three
//! surfaces share. The last three tests cover that gate's `auto` default,
//! whose answer the spawned `crystalline mcp` process resolves before the
//! session starts, from its `--harness` argument plus this machine's install
//! receipt: `connect_onboarded` drives a session with that answer already
//! decided, the way the bridge and the daemon hand it over.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use crystalline_core::config::{DomainEntry, GlobalConfig, ResponseFormat, ServiceConfig};
use crystalline_index::{StoreLock, TursoStore};
use crystalline_service::Engine;
use crystalline_service::mcp::{HarnessGate, McpServer};
use crystalline_service::skills_seen::SkillsListRecorder;
use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequestParams, GetPromptRequestParams, GetSkillRequestParams,
    ReadResourceDirectoryRequestParams, ReadResourceRequestParams, ReadResourceResult,
    ResourceContents, SkillResources,
};
use rmcp::service::{Peer, RunningService};
use serde_json::{Value, json};

/// The skills served through the skills extension, in served order: the
/// shipped ones without `crystalline-intelligence`, which ships only as the
/// Claude Desktop zip.
const SERVED_SKILL_NAMES: [&str; 6] = [
    "crystalline-routing",
    "crystalline-capture",
    "crystalline-schema",
    "crystalline-collaboration",
    "crystalline-provisioning",
    "crystalline-presentation",
];

/// A folder skill's SKILL.md, with the version a later test reads.
const TIDE_SKILL_MD: &str = "---\nname: tide-tables\ndescription: Read the tide tables for the harbour before a launch.\nmetadata:\n  version: 1.2.0\n---\n\n# Tide tables\n\nRead the table, then plan the launch.\n";

/// One domain's folder skills for [`Harness::with_folder_skills`]: each skill
/// by name with its files (path, bytes).
type DomainSkills<'a> = (&'a str, &'a [(&'a str, &'a [(&'a str, &'a [u8])])]);

struct Harness {
    _tmp: tempfile::TempDir,
    engine: Arc<Engine>,
}

impl Harness {
    async fn new(domains: &[&str]) -> Harness {
        Harness::build(domains, false, None).await
    }

    /// A harness whose engine serves the content API read-only, where the
    /// `skills` tool must stay visible: reading a skill is a read.
    async fn new_read_only(domains: &[&str]) -> Harness {
        Harness::build(domains, true, None).await
    }

    /// A harness whose config sets `skills.serve` before the engine is built.
    /// That is the only way to change the served surface now: the effective
    /// value is snapshotted at engine construction, so a `configure` call on a
    /// live engine writes the setting for the next start and moves nothing.
    async fn with_skills_serve(domains: &[&str], value: &str) -> Harness {
        Harness::build(domains, false, Some(value)).await
    }

    /// A harness whose domains ship folder skills, each domain decided
    /// "serve everything" in the config before the engine is built (a live
    /// engine keeps its startup snapshot of the decisions).
    async fn with_folder_skills(domains: &[DomainSkills<'_>]) -> Harness {
        Harness::with_folder_skills_serving(domains, None).await
    }

    /// [`Harness::with_folder_skills`] with `skills.serve` set as well.
    async fn with_folder_skills_serving(
        domains: &[DomainSkills<'_>],
        skills_serve: Option<&str>,
    ) -> Harness {
        let names: Vec<&str> = domains.iter().map(|(d, _)| *d).collect();
        Harness::build_with(&names, false, skills_serve, |root, cfg| {
            for (domain, skills) in domains {
                let dir = root.join(domain);
                for (name, files) in *skills {
                    crate::support::write_provisioned_skill(&dir, name, files);
                }
                cfg.domains.get_mut(*domain).unwrap().provision =
                    Some(crystalline_core::config::Provision::all());
            }
        })
        .await
    }

    /// A harness serving the committed fixture domain
    /// `crates/core/tests/fixtures/served-skill` as `fixture`, decided "serve
    /// everything". The folder is copied byte for byte into the tempdir and
    /// the copy is registered, never the committed folder: sync writes
    /// generated files into a file domain, which would dirty the repo.
    async fn with_fixture_skill() -> Harness {
        Harness::build_with(&[], false, None, |root, cfg| {
            let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../core/tests/fixtures/served-skill");
            let target = root.join("fixture");
            copy_tree(&source, &target);
            let mut entry = DomainEntry::file(target);
            entry.provision = Some(crystalline_core::config::Provision::all());
            cfg.domains.insert("fixture".to_string(), entry);
        })
        .await
    }

    async fn build(domains: &[&str], read_only: bool, skills_serve: Option<&str>) -> Harness {
        Harness::build_with(domains, read_only, skills_serve, |_, _| {}).await
    }

    async fn build_with(
        domains: &[&str],
        read_only: bool,
        skills_serve: Option<&str>,
        prepare: impl FnOnce(&std::path::Path, &mut GlobalConfig),
    ) -> Harness {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let mut cfg = GlobalConfig::default();
        for d in domains {
            let dir = root.join(d);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("MANIFEST.md"),
                format!(
                    "---\ntype: manifest\ntitle: {d}\npermalink: manifest\ntags:\n  - manifest\nstatus: current\nrecorded_at: 2026-01-01\n---\n\n# {d}\n\n## Scope\n\n- Everything about {d}\n\n## When to Use\n\n- Route here for {d} questions\n"
                ),
            )
            .unwrap();
            cfg.domains.insert(d.to_string(), DomainEntry::file(dir));
        }
        // Pin JSON so the tool assertions stay on data semantics rather than
        // on the TOON encoding, which has its own tests.
        cfg.service = Some(ServiceConfig {
            response_format: Some(ResponseFormat::Json),
            ..ServiceConfig::default()
        });
        if let Some(value) = skills_serve {
            crystalline_service::settings::apply(&mut cfg, "skills.serve", value).unwrap();
        }
        prepare(&root, &mut cfg);
        let config_path = root.join("config.yaml");
        crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
        // The `configure` tool's snapshot reads the GitHub credential once
        // github.enabled is on, and a test here can turn it on mid-call, so
        // point the token store at the tempdir: nothing in this file may
        // reach the developer's real OS keychain.
        let token_store = root.join("token-store");
        std::fs::create_dir_all(&token_store).unwrap();
        let store = TursoStore::open_in_memory().await.unwrap();
        let engine = Arc::new(
            Engine::new(
                Arc::new(StoreLock::new(store)),
                cfg,
                None,
                Some(config_path),
            )
            .with_token_store_dir(token_store)
            .with_state_dir(root.join("state"))
            .with_read_only(read_only),
        );
        engine.sync(None).await.unwrap();
        Harness { _tmp: tmp, engine }
    }

    async fn connect(
        &self,
    ) -> (
        RunningService<RoleClient, ()>,
        RunningService<rmcp::RoleServer, McpServer>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let engine = self.engine.clone();
        let server_task =
            tokio::spawn(
                async move { rmcp::serve_server(McpServer::new(engine), server_io).await },
            );
        let client = rmcp::serve_client((), client_io).await.unwrap();
        let server = server_task.await.unwrap().unwrap();
        (client, server)
    }

    /// Open a stdio connection served the way the `crystalline mcp` bridge
    /// serves one whose spawning harness this machine has already onboarded.
    ///
    /// The client's own `initialize` name is deliberately not part of it any
    /// more: the answer is resolved by the spawned process before the session
    /// starts (from its `--harness` argument and this machine's receipt) and
    /// handed to the server, so a test drives the resolved answer rather than
    /// a client name.
    async fn connect_onboarded(
        &self,
        onboarded: bool,
    ) -> (
        RunningService<RoleClient, ()>,
        RunningService<rmcp::RoleServer, McpServer>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let engine = self.engine.clone();
        let server_task = tokio::spawn(async move {
            rmcp::serve_server(
                McpServer::new(engine).with_onboarded_harness(onboarded),
                server_io,
            )
            .await
        });
        let client = rmcp::serve_client((), client_io).await.unwrap();
        let server = server_task.await.unwrap().unwrap();
        (client, server)
    }

    /// Open a stdio connection served the way the embedded stack of
    /// `crystalline mcp --harness <id>` serves one: with `gate` and a
    /// recorder for the harness's `skills/list` requests.
    async fn connect_recording(
        &self,
        gate: HarnessGate,
        recorder: Arc<SkillsListRecorder>,
    ) -> (
        RunningService<RoleClient, ()>,
        RunningService<rmcp::RoleServer, McpServer>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let engine = self.engine.clone();
        let server_task = tokio::spawn(async move {
            let server = McpServer::new(engine)
                .with_harness_gate(gate)
                .with_skills_list_recorder(recorder);
            rmcp::serve_server(server, server_io).await
        });
        let client = rmcp::serve_client((), client_io).await.unwrap();
        let server = server_task.await.unwrap().unwrap();
        (client, server)
    }

    /// Open a stdio connection served with `gate`, the two facts the spawned
    /// process resolved before the session started.
    async fn connect_gated(
        &self,
        gate: HarnessGate,
    ) -> (
        RunningService<RoleClient, ()>,
        RunningService<rmcp::RoleServer, McpServer>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let engine = self.engine.clone();
        let server_task = tokio::spawn(async move {
            rmcp::serve_server(McpServer::new(engine).with_harness_gate(gate), server_io).await
        });
        let client = rmcp::serve_client((), client_io).await.unwrap();
        let server = server_task.await.unwrap().unwrap();
        (client, server)
    }
}

/// Copy every file under `from` to the same place under `to`, byte for byte
/// with `std::fs::copy`.
fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Call a tool, returning the raw text of its first content block on success.
async fn call_text(peer: &Peer<RoleClient>, tool: &str, args: Value) -> Result<String, String> {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    match peer.call_tool(params).await {
        Ok(result) => {
            let v = serde_json::to_value(&result).unwrap();
            Ok(v.pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string())
        }
        Err(e) => Err(e.to_string()),
    }
}

async fn tool_names(peer: &Peer<RoleClient>) -> Vec<String> {
    peer.list_tools(Default::default())
        .await
        .unwrap()
        .tools
        .iter()
        .map(|t| t.name.to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_skills_tool_indexes_every_shipped_skill_and_serves_one_in_full() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let index: Value = serde_json::from_str(&call_text(peer, "skills", json!({})).await.unwrap())
        .expect("the index is JSON");
    let listed = index["skills"].as_array().expect("skills array");
    let names: Vec<&str> = listed
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, SERVED_SKILL_NAMES, "every served skill is indexed");
    for entry in listed {
        let description = entry["description"].as_str().unwrap_or_default();
        assert!(
            !description.is_empty(),
            "a skill without a description cannot be routed to: {entry}"
        );
    }

    // Fetching one by name returns the playbook verbatim, not JSON-wrapped.
    let routing = call_text(peer, "skills", json!({ "name": "crystalline-routing" }))
        .await
        .unwrap();
    assert_eq!(
        routing,
        crystalline_core::skill("crystalline-routing")
            .unwrap()
            .content
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_skill_name_names_the_ones_that_ship() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;

    let err = call_text(
        client.peer(),
        "skills",
        json!({ "name": "crystalline-nonesuch" }),
    )
    .await
    .unwrap_err();
    for name in SERVED_SKILL_NAMES {
        assert!(err.contains(name), "{name} missing from: {err}");
    }
}

/// `eng` ships `tide-tables` (with a script and a picture), a `shared` that
/// `ops` ships too, and a `crystalline-routing` of its own; both domains are
/// decided "serve everything".
async fn two_domain_harness() -> Harness {
    Harness::with_folder_skills(&[
        (
            "eng",
            &[
                (
                    "tide-tables",
                    &[
                        ("SKILL.md", TIDE_SKILL_MD.as_bytes()),
                        ("scripts/chart.sh", b"echo hi\n"),
                        ("logo.png", &[0x89, b'P', b'N', b'G', 0, 0xff]),
                    ],
                ),
                (
                    "shared",
                    &[(
                        "SKILL.md",
                        b"---\nname: shared\ndescription: Use when eng shares a habit.\n---\n\n# Eng shared\n",
                    )],
                ),
                (
                    "crystalline-routing",
                    &[(
                        "SKILL.md",
                        b"---\nname: crystalline-routing\ndescription: Use when eng routes its own way.\n---\n\n# Eng routing\n",
                    )],
                ),
            ],
        ),
        (
            "ops",
            &[(
                "shared",
                &[(
                    "SKILL.md",
                    b"---\nname: shared\ndescription: Use when ops shares a habit.\n---\n\n# Ops shared\n",
                )],
            )],
        ),
    ])
    .await
}

/// The index carries every served skill with its domain, version and
/// source; a name two skills share is shown as `<domain>/<name>`, a
/// built-in always keeps its bare name, and the consolidated skill is left
/// out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_skills_tool_lists_domain_skills_with_domain_version_and_source() {
    let h = two_domain_harness().await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let index: Value =
        serde_json::from_str(&call_text(peer, "skills", json!({})).await.unwrap()).unwrap();
    let rows = index["skills"].as_array().unwrap();
    let tide = rows
        .iter()
        .find(|r| r["name"] == json!("tide-tables"))
        .unwrap();
    assert_eq!(
        (
            tide["domain"].clone(),
            tide["version"].clone(),
            tide["source"].clone()
        ),
        (json!("eng"), json!("1.2.0"), json!("folder"))
    );
    let names: Vec<&str> = rows.iter().filter_map(|r| r["name"].as_str()).collect();
    assert!(
        names.contains(&"eng/shared")
            && names.contains(&"ops/shared")
            && !names.contains(&"shared"),
        "{names:?}"
    );
    assert!(
        names.contains(&"crystalline-routing") && names.contains(&"eng/crystalline-routing"),
        "{names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|n| n.ends_with("crystalline-intelligence")),
        "{names:?}"
    );
    assert_eq!(&names[..SERVED_SKILL_NAMES.len()], SERVED_SKILL_NAMES);
    let routing = rows
        .iter()
        .find(|r| r["name"] == json!("crystalline-routing"))
        .unwrap();
    assert_eq!(
        (routing["domain"].clone(), routing["source"].clone()),
        (Value::Null, json!("built-in"))
    );
    assert_eq!(routing["version"], json!(crystalline_core::VERSION));
}

/// A skill reads by name as its SKILL.md verbatim, one of its files by name
/// and path; a binary file is pointed at its resource uri, an unknown file
/// names the skill's files, and a file without a name is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_skills_tool_reads_a_skill_and_one_of_its_files() {
    let h = two_domain_harness().await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    assert_eq!(
        call_text(peer, "skills", json!({ "name": "tide-tables" }))
            .await
            .unwrap(),
        TIDE_SKILL_MD
    );
    assert_eq!(
        call_text(
            peer,
            "skills",
            json!({ "name": "tide-tables", "file": "scripts/chart.sh" })
        )
        .await
        .unwrap(),
        "echo hi\n"
    );
    let binary = call_text(
        peer,
        "skills",
        json!({ "name": "tide-tables", "file": "logo.png" }),
    )
    .await
    .unwrap();
    assert!(
        binary.contains("skill://domain/eng/tide-tables/logo.png") && binary.contains("6 bytes"),
        "{binary}"
    );
    let err = call_text(
        peer,
        "skills",
        json!({ "name": "tide-tables", "file": "nope.sh" }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("scripts/chart.sh") && err.contains("skills: "),
        "{err}"
    );
    let err = call_text(peer, "skills", json!({ "file": "scripts/chart.sh" }))
        .await
        .unwrap_err();
    assert!(err.contains("name"), "{err}");
}

/// A bare name only domain skills share is refused with the qualified
/// choices; a built-in keeps the bare name beside a domain skill of the same
/// name; the consolidated skill is no longer indexed but still reads by name
/// until 0.39.0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_name_two_domains_share_is_read_by_domain_and_name() {
    let h = two_domain_harness().await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let err = call_text(peer, "skills", json!({ "name": "shared" }))
        .await
        .unwrap_err();
    assert!(
        err.contains("eng/shared") && err.contains("ops/shared"),
        "{err}"
    );
    let ops = call_text(peer, "skills", json!({ "name": "ops/shared" }))
        .await
        .unwrap();
    assert!(
        ops.contains("name: shared") && ops.contains("# Ops shared"),
        "{ops}"
    );
    let builtin = crystalline_core::skill("crystalline-routing")
        .unwrap()
        .content;
    assert_eq!(
        call_text(peer, "skills", json!({ "name": "crystalline-routing" }))
            .await
            .unwrap(),
        builtin
    );
    assert_ne!(
        call_text(peer, "skills", json!({ "name": "eng/crystalline-routing" }))
            .await
            .unwrap(),
        builtin
    );
    assert_eq!(
        call_text(
            peer,
            "skills",
            json!({ "name": "crystalline-intelligence" })
        )
        .await
        .unwrap(),
        crystalline_core::skill("crystalline-intelligence")
            .unwrap()
            .content
    );
}

/// With `skills.serve` off the tool serves the built-ins only, so a domain
/// skill's name is unknown to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_skills_serve_off_the_tool_knows_only_the_built_ins() {
    let h = Harness::with_folder_skills_serving(
        &[(
            "eng",
            &[("tide-tables", &[("SKILL.md", TIDE_SKILL_MD.as_bytes())])],
        )],
        Some("false"),
    )
    .await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let index = call_text(peer, "skills", json!({})).await.unwrap();
    assert!(!index.contains("tide-tables"), "{index}");
    let err = call_text(peer, "skills", json!({ "name": "tide-tables" }))
        .await
        .unwrap_err();
    assert!(err.contains("no skill named 'tide-tables'"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resources_list_the_skills_and_read_back_their_playbooks() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let resources = peer.list_resources(Default::default()).await.unwrap();
    let uris: Vec<&str> = resources
        .resources
        .iter()
        .map(|r| r.uri.as_str())
        .collect::<Vec<_>>();
    let expected: Vec<String> = SERVED_SKILL_NAMES
        .iter()
        .map(|n| format!("skill://builtin/{n}/SKILL.md"))
        .collect();
    assert_eq!(
        uris,
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    for r in &resources.resources {
        assert_eq!(r.mime_type.as_deref(), Some("text/markdown"), "{}", r.uri);
        assert!(
            r.description.as_deref().is_some_and(|d| !d.is_empty()),
            "{} carries its skill's description",
            r.uri
        );
    }

    let read = peer
        .read_resource(ReadResourceRequestParams::new(
            "skill://builtin/crystalline-capture/SKILL.md",
        ))
        .await
        .unwrap();
    let contents = serde_json::to_value(&read.contents[0]).unwrap();
    assert_eq!(
        contents["text"].as_str().unwrap(),
        crystalline_core::skill("crystalline-capture")
            .unwrap()
            .content
    );
    assert_eq!(contents["mimeType"].as_str(), Some("text/markdown"));

    let err = peer
        .read_resource(ReadResourceRequestParams::new("skill://nonesuch/SKILL.md"))
        .await
        .unwrap_err()
        .to_string();
    for uri in &expected {
        assert!(err.contains(uri), "{uri} missing from: {err}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_two_prompts_carry_the_live_routing_block_and_the_static_snippet() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    let listed = peer.list_prompts(Default::default()).await.unwrap();
    let mut names: Vec<&str> = listed.prompts.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, vec!["connector", "onboarding"]);
    for p in &listed.prompts {
        assert!(
            p.description.as_deref().is_some_and(|d| !d.is_empty()),
            "{} needs a description a client can show",
            p.name
        );
    }

    let onboarding = peer
        .get_prompt(GetPromptRequestParams::new("onboarding"))
        .await
        .unwrap();
    let text = prompt_text(&onboarding);
    assert!(
        text.contains("CRYSTALLINE KNOWLEDGE ROUTING"),
        "the live routing block: {text}"
    );
    assert!(text.contains("eng"), "the registered domain: {text}");

    let connector = peer
        .get_prompt(GetPromptRequestParams::new("connector"))
        .await
        .unwrap();
    assert_eq!(prompt_text(&connector), crystalline_core::CONNECTOR_SNIPPET);
}

/// The text of a prompt result's single message.
fn prompt_text(result: &rmcp::model::GetPromptResult) -> String {
    let v = serde_json::to_value(result).unwrap();
    v.pointer("/messages/0/content/text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_skills_serve_off_empties_the_lists_while_direct_reads_answer() {
    // The setting is now read once, while the engine is built: SEP-2567
    // forbids a list moving as a side effect of a request on the connection,
    // and this file's whole subject is three lists that `skills.serve` shapes.
    // So the flip happens before anything connects, where it used to happen
    // through `configure` mid-session. The hidden-not-disabled assertions
    // below are unchanged and are why this test was not replaced.
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();
    assert!(tool_names(peer).await.contains(&"skills".to_string()));
    drop(client);

    let h = Harness::with_skills_serve(&["eng"], "false").await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    assert!(
        !tool_names(peer).await.contains(&"skills".to_string()),
        "the tool is hidden while the gate is off"
    );
    assert!(
        peer.list_resources(Default::default())
            .await
            .unwrap()
            .resources
            .is_empty(),
        "no skill resources are advertised while the gate is off"
    );
    assert!(
        peer.list_prompts(Default::default())
            .await
            .unwrap()
            .prompts
            .is_empty(),
        "no prompts are advertised while the gate is off"
    );

    // Hidden, not disabled: a client holding a name or a uri from an earlier
    // listing still gets the bytes, exactly like every other gated tool.
    let routing = call_text(peer, "skills", json!({ "name": "crystalline-routing" }))
        .await
        .unwrap();
    assert_eq!(
        routing,
        crystalline_core::skill("crystalline-routing")
            .unwrap()
            .content
    );
    let read = peer
        .read_resource(ReadResourceRequestParams::new(
            "skill://crystalline-routing/SKILL.md",
        ))
        .await
        .expect("a direct resource read answers while the gate is off");
    assert!(!read.contents.is_empty());
    let connector = peer
        .get_prompt(GetPromptRequestParams::new("connector"))
        .await
        .expect("a direct prompt read answers while the gate is off");
    assert_eq!(prompt_text(&connector), crystalline_core::CONNECTOR_SNIPPET);

    // And the write still lands, it just applies at the next start: the value
    // is saved and reported, while this connection keeps the surface it was
    // built with.
    let snapshot: Value = serde_json::from_str(
        &call_text(
            peer,
            "configure",
            json!({ "set": { "skills.serve": "true" } }),
        )
        .await
        .unwrap(),
    )
    .expect("the snapshot is JSON");
    let written = snapshot["settings"]
        .as_array()
        .and_then(|s| s.iter().find(|v| v["key"] == json!("skills.serve")))
        .cloned()
        .expect("the key is in the registry snapshot");
    assert_eq!(written["value"], json!("true"), "the write lands");
    assert!(
        !tool_names(peer).await.contains(&"skills".to_string()),
        "and does not move this connection's list"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_serving_still_teaches_the_skills() {
    let h = Harness::new_read_only(&["eng"]).await;
    let (client, _server) = h.connect().await;
    let peer = client.peer();

    assert!(
        tool_names(peer).await.contains(&"skills".to_string()),
        "reading a skill is a read"
    );
    assert_eq!(
        peer.list_resources(Default::default())
            .await
            .unwrap()
            .resources
            .len(),
        SERVED_SKILL_NAMES.len()
    );
}

/// The row the feature exists for: a session spawned by a harness this
/// machine has already onboarded is served none of the three lists, because
/// that harness has the six skills as files and onboards itself from its own
/// session hook.
///
/// **This is the same saving the receipt match used to buy, from an input
/// SEP-2567 allows.** The old version keyed on the client's own `initialize`
/// name, which is per-connection variation; this one keys on what the spawned
/// process was registered with, which is deployment configuration and is
/// identical for every connection this endpoint can serve.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_onboarded_harness_is_served_none_of_the_three_lists() {
    let h = Harness::new(&["eng"]).await;

    let (client, _server) = h.connect_onboarded(true).await;
    let peer = client.peer();

    assert!(
        !tool_names(peer).await.contains(&"skills".to_string()),
        "the tool is withheld from a harness that already has the skills"
    );
    assert!(
        peer.list_resources(Default::default())
            .await
            .unwrap()
            .resources
            .is_empty(),
        "and so are the resources"
    );
    assert!(
        peer.list_prompts(Default::default())
            .await
            .unwrap()
            .prompts
            .is_empty(),
        "and the prompts"
    );

    // And the direct reads answer, as they always did.
    let routing = call_text(peer, "skills", json!({ "name": "crystalline-routing" }))
        .await
        .unwrap();
    assert_eq!(
        routing,
        crystalline_core::skill("crystalline-routing")
            .unwrap()
            .content
    );
    let read = peer
        .read_resource(ReadResourceRequestParams::new(
            "skill://crystalline-routing/SKILL.md",
        ))
        .await
        .expect("a direct resource read answers");
    assert!(!read.contents.is_empty());
    let connector = peer
        .get_prompt(GetPromptRequestParams::new("connector"))
        .await
        .expect("a direct prompt read answers");
    assert_eq!(prompt_text(&connector), crystalline_core::CONNECTOR_SNIPPET);
}

/// A hook in the receipt is not enough to hide the skills: until a live check
/// has confirmed that the harness loads them as files, an installed but
/// unverified hook keeps the tool, the six resources and the two prompts
/// listed, so nothing is lost if the harness turns out to drop them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_installed_but_unverified_hook_keeps_the_whole_surface() {
    let h = Harness::new(&["eng"]).await;

    let (client, _server) = h
        .connect_gated(HarnessGate {
            hook_installed: true,
            onboarding_verified: false,
            unattended: false,
            run_domain: None,
            run_loop: None,
            skill_delivery: None,
            skills_mcp_off: false,
        })
        .await;
    let peer = client.peer();

    assert!(
        tool_names(peer).await.contains(&"skills".to_string()),
        "the skills tool stays listed"
    );
    let resources = peer.list_resources(Default::default()).await.unwrap();
    let uris: Vec<&str> = resources.resources.iter().map(|r| r.uri.as_str()).collect();
    let expected: Vec<String> = SERVED_SKILL_NAMES
        .iter()
        .map(|n| format!("skill://builtin/{n}/SKILL.md"))
        .collect();
    assert_eq!(uris.len(), 6, "all six skill resources stay listed");
    assert_eq!(
        uris,
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    let prompts = peer.list_prompts(Default::default()).await.unwrap();
    let mut names: Vec<String> = prompts.prompts.iter().map(|p| p.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["connector", "onboarding"]);
}

/// The other side of the same coin, and it is the default: every session
/// whose answer is anything but "already onboarded" keeps the whole surface.
/// That covers a registration predating the `--harness` argument, an
/// unrecognized harness id, a missing receipt and every HTTP client. Kept
/// beside the test above so the pair reads as one decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_with_no_resolved_harness_keeps_the_whole_surface() {
    let h = Harness::new(&["eng"]).await;

    let (client, _server) = h.connect_onboarded(false).await;
    let peer = client.peer();

    assert!(tool_names(peer).await.contains(&"skills".to_string()));
    assert!(
        client.peer_info().unwrap().capabilities.supports_skills(),
        "the skills extension is declared"
    );
    assert_eq!(
        peer.list_resources(Default::default())
            .await
            .unwrap()
            .resources
            .len(),
        SERVED_SKILL_NAMES.len()
    );
    assert_eq!(
        peer.list_prompts(Default::default())
            .await
            .unwrap()
            .prompts
            .len(),
        2
    );
}

/// A verified harness that gets its skills over MCP has no skill files on
/// disk, so it keeps the whole surface: the `skills` tool, the extension and
/// a full `skills/list`, with the built-in resources and prompts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_harness_on_mcp_delivery_keeps_the_skills_tool_and_the_extension() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h
        .connect_gated(HarnessGate {
            hook_installed: true,
            onboarding_verified: true,
            skill_delivery: Some(crystalline_core::SkillDelivery::Mcp),
            ..HarnessGate::default()
        })
        .await;
    let peer = client.peer();

    assert!(tool_names(peer).await.contains(&"skills".to_string()));
    assert!(client.peer_info().unwrap().capabilities.supports_skills());
    let skills = peer.list_all_skills().await.unwrap();
    assert!(
        skills
            .iter()
            .any(|s| s.uri == "skill://builtin/crystalline-routing/SKILL.md"),
        "{:?}",
        skills.iter().map(|s| &s.uri).collect::<Vec<_>>()
    );
    assert_eq!(
        peer.list_resources(Default::default())
            .await
            .unwrap()
            .resources
            .len(),
        SERVED_SKILL_NAMES.len()
    );
    assert_eq!(
        peer.list_prompts(Default::default())
            .await
            .unwrap()
            .prompts
            .len(),
        2
    );
}

/// A verified harness that gets its skills as files keeps the extension, so
/// its `skills/list` is still answered (and recorded as evidence), but the
/// list is empty and the `skills` tool is not listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_harness_on_files_keeps_the_extension_and_an_empty_list() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h
        .connect_gated(HarnessGate {
            hook_installed: true,
            onboarding_verified: true,
            skill_delivery: Some(crystalline_core::SkillDelivery::Files),
            ..HarnessGate::default()
        })
        .await;
    let peer = client.peer();

    assert!(client.peer_info().unwrap().capabilities.supports_skills());
    assert!(peer.list_all_skills().await.unwrap().is_empty());
    assert!(!tool_names(peer).await.contains(&"skills".to_string()));
}

/// The override `skills.mcp.<harness>: off` takes the extension away: it is
/// not declared, and rmcp answers `skills/list` for an undeclared extension
/// with method not found, -32601.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn override_off_declares_no_extension() {
    let h = Harness::new(&["eng"]).await;
    let (client, _server) = h
        .connect_gated(HarnessGate {
            hook_installed: true,
            onboarding_verified: true,
            skill_delivery: Some(crystalline_core::SkillDelivery::Files),
            skills_mcp_off: true,
            ..HarnessGate::default()
        })
        .await;
    assert!(!client.peer_info().unwrap().capabilities.supports_skills());
    let err = client
        .peer()
        .list_skills(None)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("-32601")
            || err.contains("method not found")
            || err.contains("MethodNotFound"),
        "{err}"
    );
}

/// `skills.serve` decides the surface, and it no longer consults who
/// connected. **This test's subject was the mid-session flip** - it used to
/// straddle a `configure` on one connection and assert the same peer saw the
/// change, which is SEP-2567's side-effect prohibition verbatim. The value is
/// snapshotted at engine construction now, so the same three rows are proved
/// the way a user actually gets them: one engine per value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_setting_decides_the_surface_for_an_onboarded_harness_too() {
    for (value, listed) in [("auto", false), ("true", true), ("false", false)] {
        let h = Harness::with_skills_serve(&["eng"], value).await;

        let (client, _server) = h.connect_onboarded(true).await;
        let peer = client.peer();
        assert_eq!(
            tool_names(peer).await.contains(&"skills".to_string()),
            listed,
            "skills.serve={value} decides the surface for an onboarded harness: \
             an explicit value always wins over the resolved answer"
        );
        assert_eq!(
            peer.list_prompts(Default::default())
                .await
                .unwrap()
                .prompts
                .len(),
            if listed { 2 } else { 0 },
            "the prompts follow the same gate"
        );
    }
}

/// The server declares the skills extension, with directory read, beside the
/// resources capability it requires.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_declares_the_skills_extension_with_directory_read() {
    let h = Harness::new(&["eng"]).await;
    let (client, _s) = h.connect().await;
    let caps = &client.peer_info().unwrap().capabilities;
    assert!(caps.supports_skills() && caps.supports_directory_read());
}

/// `skills/list` serves the built-ins first, then each domain's folder
/// skills, every entry a manifest the protocol's own validator accepts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_list_serves_built_ins_then_folder_skills_with_valid_manifests() {
    let h = Harness::with_folder_skills(&[(
        "eng",
        &[(
            "tide-tables",
            &[
                ("SKILL.md", TIDE_SKILL_MD.as_bytes()),
                ("scripts/chart.sh", b"echo hi\n"),
            ],
        )],
    )])
    .await;
    let (client, _s) = h.connect().await;
    let skills = client.peer().list_all_skills().await.unwrap();
    let uris: Vec<&str> = skills.iter().map(|s| s.uri.as_str()).collect();
    let mut expected: Vec<String> = SERVED_SKILL_NAMES
        .iter()
        .map(|n| format!("skill://builtin/{n}/SKILL.md"))
        .collect();
    expected.push("skill://domain/eng/tide-tables/SKILL.md".into());
    assert_eq!(uris, expected);
    rmcp::model::validate_skills(&skills).unwrap();
    let tide = skills.last().unwrap();
    assert_eq!(tide.frontmatter.name, "tide-tables");
    let SkillResources::Files(files) = &tide.resources else {
        panic!("a folder skill lists its files: {tide:?}")
    };
    assert_eq!(
        files.iter().map(|f| f.uri.as_str()).collect::<Vec<_>>(),
        [
            "skill://domain/eng/tide-tables/SKILL.md",
            "skill://domain/eng/tide-tables/scripts/chart.sh"
        ]
    );
}

/// `resources/directory/read` lists the direct children of a skill folder:
/// files with their mime, subfolders as `inode/directory`, sorted by name; a
/// file, a missing folder, an unknown skill and a legacy shape are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_folder_lists_its_direct_children() {
    let h = Harness::with_folder_skills(&[(
        "eng",
        &[(
            "tide-tables",
            &[
                ("SKILL.md", TIDE_SKILL_MD.as_bytes()),
                ("README.md", b"# Read me\n"),
                ("scripts/chart.sh", b"echo hi\n"),
            ],
        )],
    )])
    .await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let root = peer
        .read_resource_directory(ReadResourceDirectoryRequestParams::new(
            "skill://domain/eng/tide-tables",
        ))
        .await
        .unwrap();
    let got: Vec<(String, Option<String>)> = root
        .resources
        .iter()
        .map(|r| (r.uri.clone(), r.mime_type.clone()))
        .collect();
    assert_eq!(
        got,
        [
            (
                "skill://domain/eng/tide-tables/README.md".into(),
                Some("text/markdown".into())
            ),
            (
                "skill://domain/eng/tide-tables/SKILL.md".into(),
                Some("text/markdown".into())
            ),
            (
                "skill://domain/eng/tide-tables/scripts".into(),
                Some("inode/directory".into())
            ),
        ]
    );
    let scripts = peer
        .read_resource_directory(ReadResourceDirectoryRequestParams::new(
            "skill://domain/eng/tide-tables/scripts/",
        ))
        .await
        .unwrap();
    assert_eq!(scripts.resources.len(), 1);
    let built_in = peer
        .read_resource_directory(ReadResourceDirectoryRequestParams::new(
            "skill://builtin/crystalline-routing",
        ))
        .await
        .unwrap();
    assert!(!built_in.resources.is_empty());
    for bad in [
        "skill://domain/eng/tide-tables/SKILL.md",
        "skill://domain/eng/nonesuch",
        "skill://domain/eng/tide-tables/nope",
        "skill://eng/tide-tables",
    ] {
        assert!(
            peer.read_resource_directory(ReadResourceDirectoryRequestParams::new(bad))
                .await
                .is_err(),
            "{bad}"
        );
    }
}

/// A folder skill whose frontmatter name does not match its folder is left
/// out; the domain's other skills are still listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_broken_folder_skill_leaves_the_rest_listed() {
    let good = "---\nname: good\ndescription: A good skill.\n---\n\n# Good\n";
    let mismatch = "---\nname: other\ndescription: Its name is not its folder.\n---\n\n# Other\n";
    let h = Harness::with_folder_skills(&[(
        "eng",
        &[
            ("good", &[("SKILL.md", good.as_bytes())]),
            ("mismatch", &[("SKILL.md", mismatch.as_bytes())]),
        ],
    )])
    .await;
    let (client, _s) = h.connect().await;
    let skills = client.peer().list_all_skills().await.unwrap();
    assert!(
        skills
            .iter()
            .any(|s| s.uri == "skill://domain/eng/good/SKILL.md"),
        "{skills:?}"
    );
    assert!(
        !skills.iter().any(|s| s.uri.contains("mismatch")),
        "{skills:?}"
    );
    // The two methods agree: a skill the list leaves out is unknown to
    // skills/get, an invalid-params answer rather than an internal error.
    let err = client
        .peer()
        .get_skill(GetSkillRequestParams::new(
            "skill://domain/eng/mismatch/SKILL.md",
        ))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("unknown skill 'skill://domain/eng/mismatch/SKILL.md'"),
        "{err}"
    );
}

/// `skills/get` echoes the uri it was asked for, and refuses with invalid
/// params a legacy uri, an unknown skill, the consolidated skill and a
/// domain skill nobody ships.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_get_echoes_the_uri_and_refuses_a_legacy_one() {
    let h = Harness::new(&["eng"]).await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let got = peer
        .get_skill(GetSkillRequestParams::new(
            "skill://builtin/crystalline-capture/SKILL.md",
        ))
        .await
        .unwrap();
    assert_eq!(
        got.skill.uri,
        "skill://builtin/crystalline-capture/SKILL.md"
    );
    assert_eq!(got.skill.frontmatter.name, "crystalline-capture");
    for bad in [
        "skill://crystalline-capture/SKILL.md",
        "skill://builtin/nonesuch/SKILL.md",
        "skill://builtin/crystalline-intelligence/SKILL.md",
        "skill://domain/eng/nonesuch/SKILL.md",
    ] {
        let err = peer
            .get_skill(GetSkillRequestParams::new(bad))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("-32602")
                || err.contains("invalid params")
                || err.contains("InvalidParams"),
            "{bad}: {err}"
        );
    }
}

/// `skills.serve: false` withholds the extension, so rmcp answers
/// `skills/list` with method not found. Under `auto` a harness that is
/// onboarded and has its files on disk keeps the extension and gets an empty
/// list, and a session with no resolved harness gets the whole list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_serve_off_withholds_the_extension_and_an_onboarded_harness_gets_an_empty_list() {
    let off = Harness::with_skills_serve(&["eng"], "false").await;
    let (client, _s) = off.connect().await;
    assert!(!client.peer_info().unwrap().capabilities.supports_skills());
    let err = client
        .peer()
        .list_skills(None)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("-32601")
            || err.contains("method not found")
            || err.contains("MethodNotFound"),
        "{err}"
    );

    let onboarded = Harness::with_folder_skills(&[(
        "eng",
        &[("tide-tables", &[("SKILL.md", TIDE_SKILL_MD.as_bytes())])],
    )])
    .await;
    let (client, _s) = onboarded.connect_onboarded(true).await;
    assert!(client.peer_info().unwrap().capabilities.supports_skills());
    assert!(client.peer().list_all_skills().await.unwrap().is_empty());

    let (client, _s) = onboarded.connect().await;
    let uris: Vec<String> = client
        .peer()
        .list_all_skills()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.uri)
        .collect();
    assert!(
        uris.contains(&"skill://domain/eng/tide-tables/SKILL.md".to_string()),
        "{uris:?}"
    );
    assert!(
        uris.contains(&"skill://builtin/crystalline-routing/SKILL.md".to_string()),
        "{uris:?}"
    );
}

/// The text of a resource read's single content block.
fn text_of(read: ReadResourceResult) -> String {
    match read.contents.into_iter().next() {
        Some(ResourceContents::TextResourceContents { text, .. }) => text,
        other => panic!("a text resource: {other:?}"),
    }
}

/// The folder skill `mixed`, whose files cover every way bytes can be
/// mangled on the way out: CRLF line endings, a byte order mark and bytes
/// that are not UTF-8.
const MIXED_SKILL_MD: &str =
    "---\nname: mixed\ndescription: Use when a test needs files of every kind.\n---\n\n# Mixed\n";

async fn mixed_harness() -> Harness {
    Harness::with_folder_skills(&[(
        "eng",
        &[(
            "mixed",
            &[
                ("SKILL.md", MIXED_SKILL_MD.as_bytes()),
                ("crlf.md", b"a\r\nb\r\n"),
                ("bom.txt", "\u{feff}hi".as_bytes()),
                ("logo.png", &[0x89, b'P', b'N', b'G', 0, 0xff]),
            ],
        )],
    )])
    .await
}

/// The pre-0.38 uri `skill://<name>/SKILL.md` still reads back every shipped
/// skill, `crystalline-intelligence` included, until 0.39.0.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_skill_uri_still_reads_back() {
    let h = Harness::new(&["eng"]).await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    for asset in crystalline_core::SKILL_ASSETS {
        let read = peer
            .read_resource(ReadResourceRequestParams::new(
                crystalline_core::served_skill::legacy_built_in_skill_uri(asset.name),
            ))
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&read.contents[0]).unwrap()["text"],
            json!(asset.content),
            "{}",
            asset.name
        );
    }
}

/// Every digest and size `skills/list` announces verifies against the bytes
/// `resources/read` returns, and the announced frontmatter is the one the
/// served `SKILL.md` carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_announced_digest_verifies_against_the_bytes_read() {
    let h = mixed_harness().await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let skills = peer.list_all_skills().await.unwrap();
    assert!(
        skills
            .iter()
            .any(|s| s.uri == "skill://domain/eng/mixed/SKILL.md"),
        "{skills:?}"
    );
    for skill in skills {
        let SkillResources::Files(files) = &skill.resources else {
            panic!("files listed: {skill:?}")
        };
        for file in files {
            let read = peer
                .read_resource(ReadResourceRequestParams::new(file.uri.clone()))
                .await
                .unwrap();
            let bytes = match &read.contents[0] {
                ResourceContents::TextResourceContents { text, .. } => text.as_bytes().to_vec(),
                ResourceContents::BlobResourceContents { blob, .. } => BASE64.decode(blob).unwrap(),
                other => panic!("unexpected contents for {}: {other:?}", file.uri),
            };
            file.verify(&bytes)
                .unwrap_or_else(|e| panic!("{}: {e}", file.uri));
        }
        let md = text_of(
            peer.read_resource(ReadResourceRequestParams::new(skill.uri.clone()))
                .await
                .unwrap(),
        );
        assert_eq!(
            serde_json::Value::Object(
                crystalline_core::served_skill::skill_frontmatter(&md).unwrap()
            ),
            serde_json::to_value(&skill.frontmatter).unwrap(),
            "{}",
            skill.uri
        );
    }
}

/// The resources of the committed fixture skill `tide-tables`, in served
/// order: uri, digest, size. Computed once with `shasum -a 256` and `wc -c`
/// over the files in `crates/core/tests/fixtures/served-skill`, never from a
/// run of the code under test. A change to these constants means every host
/// that pinned the old digests asks the person again.
const TIDE_GOLDEN_RESOURCES: [(&str, &str, u64); 4] = [
    (
        "skill://domain/fixture/tide-tables/SKILL.md",
        "sha256:57758cd0616c80940b5dc4ceff4a4f203e69e25d9bfda661382e10366a5ba8bb",
        211,
    ),
    (
        "skill://domain/fixture/tide-tables/logo.bin",
        "sha256:ffdb519b788f33bddc8647611c3a24cc5e1a9ef5780c1f6f828a637c309ad8f1",
        6,
    ),
    (
        "skill://domain/fixture/tide-tables/refs/crlf.md",
        "sha256:58055bdcc73787eb88c78d36f0b4939e9c5dc1c3ad17e25cc85a6833cf1a0cab",
        6,
    ),
    (
        "skill://domain/fixture/tide-tables/scripts/chart.sh",
        "sha256:0a0ddf38cc0659fad1fbeb66f09979e0a1b089700e83e35579156fe2d07f6e67",
        23,
    ),
];

/// The announced frontmatter of the fixture skill, written by hand from its
/// `SKILL.md`. `name` and `description` come first because rmcp's
/// `SkillFrontmatter` declares them first; the other keys follow sorted. A
/// change here means hosts ask the person again, like the digests above.
const TIDE_GOLDEN_FRONTMATTER_JSON: &str = r#"{"name":"tide-tables","description":"Use when reading tide tables for a harbour, to find high and low water times.","metadata":{"version":"1.2.0"}}"#;

/// Stable bytes: a built-in is served byte for byte as it ships, a folder
/// skill's files byte for byte as on disk, and the digests and frontmatter
/// hosts pin do not move between releases.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn served_bytes_and_digests_are_stable() {
    let h = Harness::with_fixture_skill().await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();

    // Built-in: the digest over the shipped bytes, computed here rather than
    // a literal, so an edit to the skill text does not turn this red.
    let routing = peer
        .get_skill(GetSkillRequestParams::new(
            "skill://builtin/crystalline-routing/SKILL.md",
        ))
        .await
        .unwrap()
        .skill;
    let content = crystalline_core::skill("crystalline-routing")
        .unwrap()
        .content
        .as_bytes();
    let SkillResources::Files(files) = &routing.resources else {
        panic!("files listed: {routing:?}")
    };
    assert_eq!(
        (files[0].digest.clone(), files[0].size),
        (
            format!("sha256:{}", crate::support::sha256_hex(content)),
            content.len() as u64
        )
    );
    let read = peer
        .read_resource(ReadResourceRequestParams::new(
            "skill://builtin/crystalline-routing/SKILL.md",
        ))
        .await
        .unwrap();
    assert_eq!(text_of(read).as_bytes(), content);

    let tide = peer
        .get_skill(GetSkillRequestParams::new(
            "skill://domain/fixture/tide-tables/SKILL.md",
        ))
        .await
        .unwrap()
        .skill;
    let SkillResources::Files(files) = &tide.resources else {
        panic!("files listed: {tide:?}")
    };
    let got: Vec<(&str, &str, u64)> = files
        .iter()
        .map(|f| (f.uri.as_str(), f.digest.as_str(), f.size))
        .collect();
    assert_eq!(got, TIDE_GOLDEN_RESOURCES);
    assert_eq!(
        serde_json::to_string(&tide.frontmatter).unwrap(),
        TIDE_GOLDEN_FRONTMATTER_JSON
    );

    let blob = peer
        .read_resource(ReadResourceRequestParams::new(
            "skill://domain/fixture/tide-tables/logo.bin",
        ))
        .await
        .unwrap();
    assert!(
        matches!(
            &blob.contents[0],
            ResourceContents::BlobResourceContents { mime_type: Some(m), .. }
                if m == "application/octet-stream"
        ),
        "{blob:?}"
    );
    let crlf = text_of(
        peer.read_resource(ReadResourceRequestParams::new(
            "skill://domain/fixture/tide-tables/refs/crlf.md",
        ))
        .await
        .unwrap(),
    );
    let on_disk = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../core/tests/fixtures/served-skill/skills/tide-tables/refs/crlf.md"),
    )
    .unwrap();
    assert_eq!(crlf.as_bytes(), on_disk.as_slice());
}

/// `resources/list` lists the built-ins only, at their new uris, whatever
/// domain skills the caller is served: the list is the same for every caller
/// (SEP-2567), and domain skills are reached through `skills/list`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resources_list_is_built_ins_only_even_with_domain_skills() {
    let h = Harness::with_folder_skills(&[(
        "eng",
        &[("tide-tables", &[("SKILL.md", TIDE_SKILL_MD.as_bytes())])],
    )])
    .await;
    let (client, _s) = h.connect().await;
    let uris: Vec<String> = client
        .peer()
        .list_resources(Default::default())
        .await
        .unwrap()
        .resources
        .iter()
        .map(|r| r.uri.clone())
        .collect();
    assert_eq!(
        uris,
        SERVED_SKILL_NAMES
            .iter()
            .map(|n| format!("skill://builtin/{n}/SKILL.md"))
            .collect::<Vec<_>>()
    );
}

/// With `skills.serve: false` no domain skill is reachable, though the
/// resources capability stays declared: `resources/read` answers a domain
/// skill uri as unknown and still serves a built-in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_domain_skill_does_not_read_while_skills_serve_is_off() {
    let h = Harness::with_folder_skills_serving(
        &[(
            "eng",
            &[("tide-tables", &[("SKILL.md", TIDE_SKILL_MD.as_bytes())])],
        )],
        Some("false"),
    )
    .await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let err = peer
        .read_resource(ReadResourceRequestParams::new(
            "skill://domain/eng/tide-tables/SKILL.md",
        ))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("-32602") || err.contains("invalid params") || err.contains("InvalidParams"),
        "{err}"
    );
    assert!(
        err.contains("unknown skill 'skill://domain/eng/tide-tables/SKILL.md'"),
        "{err}"
    );
    assert!(
        peer.read_resource(ReadResourceRequestParams::new(
            "skill://builtin/crystalline-routing/SKILL.md"
        ))
        .await
        .is_ok()
    );
    // skills/get refuses it too. On the wire rmcp answers method not found
    // before our handler runs, since the extension is not declared; the
    // handler's own refusal is pinned by the unit test of
    // `refused_while_off` in `mcp_skills.rs`.
    assert!(
        peer.get_skill(GetSkillRequestParams::new(
            "skill://domain/eng/tide-tables/SKILL.md"
        ))
        .await
        .is_err()
    );
}

/// An HTTP daemon with the domain access of `domains/visibility.rs`: `open`
/// shared, `lab` private to `keeper` and shipping the folder skill
/// `lab-only`, decided "serve everything" in config.yaml and in both
/// accounts' own rows, and `out` a signed-in stranger.
struct LabHarness {
    _tmp: tempfile::TempDir,
    addr: std::net::SocketAddr,
    auth: Arc<crystalline_service::rest::AuthStore>,
}

async fn lab_harness() -> LabHarness {
    lab_harness_built(false).await
}

/// [`lab_harness`], with `open` declaring `- skills: ../lab/skills` (the
/// private domain's folder) and a third shared domain `side` declaring
/// `- skills: ../loose/skills` (a folder that is no domain, shipping
/// `stray`), both decided "serve everything".
async fn lab_harness_escaping() -> LabHarness {
    lab_harness_built(true).await
}

async fn lab_harness_built(escaping: bool) -> LabHarness {
    use crystalline_service::rest::{AuthStore, Role};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let mut cfg = GlobalConfig::default();
    for name in ["open", "lab"] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("MANIFEST.md"),
            format!(
                "---\ntype: manifest\ntitle: {name}\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# {name}\n\n## Scope\n\n- The {name} domain\n\n## When to Use\n\n- Route here for {name} questions\n"
            ),
        )
        .unwrap();
        cfg.domains
            .insert(name.to_string(), DomainEntry::file(dir.clone()));
    }
    crate::support::write_provisioned_skill(
        &root.join("lab"),
        "lab-only",
        &[(
            "SKILL.md",
            b"---\nname: lab-only\ndescription: A skill only lab readers see.\n---\n\n# lab-only\n",
        )],
    );
    // And a skill engram beside it, which only lab readers see too.
    let lab_engram = root.join("lab/agent-skills/lab-checks.md");
    std::fs::create_dir_all(lab_engram.parent().unwrap()).unwrap();
    std::fs::write(
        &lab_engram,
        skill_engram_md(
            "lab-checks",
            "description: A skill engram only lab readers see.\n",
        ),
    )
    .unwrap();
    cfg.domains.get_mut("lab").unwrap().provision =
        Some(crystalline_core::config::Provision::all());
    if escaping {
        for (name, target) in [("open", "../lab/skills"), ("side", "../loose/skills")] {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("MANIFEST.md"),
                format!(
                    "---\ntype: manifest\ntitle: {name}\npermalink: manifest\ntags:\n  - manifest\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# {name}\n\n## Scope\n\n- The {name} domain\n\n## When to Use\n\n- Route here for {name} questions\n\n## Provisioning\n\n- skills: {target}\n"
                ),
            )
            .unwrap();
            let mut entry = DomainEntry::file(dir);
            entry.provision = Some(crystalline_core::config::Provision::all());
            cfg.domains.insert(name.to_string(), entry);
        }
        let stray = root.join("loose/skills/stray");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(
            stray.join("SKILL.md"),
            "---\nname: stray\ndescription: A skill in a folder that is no domain.\n---\n\n# stray\n",
        )
        .unwrap();
    }
    cfg.auth = Some(crystalline_core::config::AuthConfig {
        mcp: Some(true),
        oauth: Some(false),
        ..crystalline_core::config::AuthConfig::default()
    });
    cfg.service = Some(ServiceConfig {
        response_format: Some(ResponseFormat::Json),
        ..ServiceConfig::default()
    });
    let config_path = root.join("config.yaml");
    crystalline_core::config::save_yaml(&config_path, &cfg).unwrap();
    // Both accounts go by their own decision, so each holds the machine's:
    // these tests are about who may read a domain, not about who decided.
    let decisions: Vec<(String, crystalline_core::config::Provision)> = cfg
        .domains
        .iter()
        .filter_map(|(name, entry)| Some((name.clone(), entry.provision.clone()?)))
        .collect();
    let store = TursoStore::open_in_memory().await.unwrap();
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

    let auth = Arc::new(AuthStore::open(&root.join("web-auth.db")).await.unwrap());
    for name in ["keeper", "out"] {
        auth.add_user(name, name, None, Role::Editor, "pw12345678")
            .await
            .unwrap();
        for (domain, decision) in &decisions {
            auth.set_account_provision(name, domain, decision)
                .await
                .unwrap();
        }
    }
    auth.set_domain_visibility("lab", true, "keeper")
        .await
        .unwrap();
    engine.set_domain_access(Arc::new(crystalline_service::DomainAccess::new(
        auth.clone(),
    )));
    let router = crystalline_service::daemon::http_router(
        engine.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        &[],
        auth.clone(),
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    LabHarness {
        _tmp: tmp,
        addr,
        auth,
    }
}

/// The first JSON-RPC payload in an SSE-framed or plain-JSON response.
fn payload(raw: &str) -> Value {
    let line = raw
        .lines()
        .map(|line| line.strip_prefix("data: ").unwrap_or(line).trim())
        .find(|line| line.starts_with('{'))
        .unwrap_or_else(|| panic!("no JSON-RPC payload in:\n{raw}"));
    serde_json::from_str(line).unwrap_or_else(|e| panic!("payload is not JSON ({e}):\n{line}"))
}

/// A skill from a domain the caller may not read is refused exactly like a
/// skill from a domain nobody registered: same code, same message with the
/// domain swapped, absent from `skills/list`. The owner reads it; a built-in
/// reads for everyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_the_caller_may_not_read_is_refused_like_an_unknown_one() {
    let h = lab_harness().await;
    let owner = crate::support::McpTestSession::open(
        &h.addr,
        Some(&h.auth.issue_mcp_token("keeper", "t").await.unwrap().token),
    )
    .await;
    let stranger = crate::support::McpTestSession::open(
        &h.addr,
        Some(&h.auth.issue_mcp_token("out", "t").await.unwrap().token),
    )
    .await;

    let read = |uri: &str| json!({ "uri": uri });
    let owner_read = payload(
        &owner
            .request(
                "resources/read",
                read("skill://domain/lab/lab-only/SKILL.md"),
            )
            .await,
    );
    assert!(owner_read["result"]["contents"].is_array(), "{owner_read}");
    let hidden = payload(
        &stranger
            .request(
                "resources/read",
                read("skill://domain/lab/lab-only/SKILL.md"),
            )
            .await,
    );
    let missing = payload(
        &stranger
            .request(
                "resources/read",
                read("skill://domain/nosuch/lab-only/SKILL.md"),
            )
            .await,
    );
    assert_eq!(hidden["error"]["code"].as_i64(), Some(-32602), "{hidden}");
    assert_eq!(
        hidden["error"]["message"]
            .as_str()
            .unwrap()
            .replace("skill://domain/lab/", "skill://domain/nosuch/"),
        missing["error"]["message"].as_str().unwrap(),
        "{hidden} vs {missing}"
    );
    let get = payload(
        &stranger
            .request(
                "skills/get",
                json!({ "uri": "skill://domain/lab/lab-only/SKILL.md" }),
            )
            .await,
    );
    assert_eq!(get["error"]["code"].as_i64(), Some(-32602), "{get}");
    let listed = payload(&stranger.request("skills/list", json!({})).await);
    assert!(listed["result"]["skills"].is_array(), "{listed}");
    assert!(!listed.to_string().contains("lab-only"), "{listed}");
    let built_in = payload(
        &stranger
            .request(
                "resources/read",
                read("skill://builtin/crystalline-routing/SKILL.md"),
            )
            .await,
    );
    assert!(built_in["result"]["contents"].is_array(), "{built_in}");
}

/// A skills root that leaves its domain serves nothing over HTTP: `open`
/// points at the private `lab` folder and `side` at a folder that is no
/// domain. A reader of `open` and `side` finds neither skill on
/// `skills/list` or the `skills` tool's index, and `skills/get`,
/// `resources/read` and `resources/directory/read` answer the unknown-skill
/// error. The keeper's reads of `lab`'s own skill show the requests are
/// well formed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skills_root_outside_its_domain_serves_nothing_over_http() {
    let h = lab_harness_escaping().await;
    let keeper = crate::support::McpTestSession::open(
        &h.addr,
        Some(&h.auth.issue_mcp_token("keeper", "t").await.unwrap().token),
    )
    .await;
    let reader = crate::support::McpTestSession::open(
        &h.addr,
        Some(&h.auth.issue_mcp_token("out", "t").await.unwrap().token),
    )
    .await;

    // The request shapes work: the keeper reads lab's skill under lab.
    let ok = payload(
        &keeper
            .request(
                "resources/directory/read",
                json!({ "uri": "skill://domain/lab/lab-only" }),
            )
            .await,
    );
    assert!(ok["result"].is_object(), "{ok}");
    let ok = payload(
        &keeper
            .request(
                "skills/get",
                json!({ "uri": "skill://domain/lab/lab-only/SKILL.md" }),
            )
            .await,
    );
    assert!(ok["result"].is_object(), "{ok}");

    for session in [&reader, &keeper] {
        let listed = payload(&session.request("skills/list", json!({})).await);
        assert!(listed["result"]["skills"].is_array(), "{listed}");
        let text = listed.to_string();
        assert!(
            !text.contains("skill://domain/open/") && !text.contains("stray"),
            "{listed}"
        );
        let index = payload(
            &session
                .request("tools/call", json!({ "name": "skills", "arguments": {} }))
                .await,
        );
        let rows: Value = serde_json::from_str(
            index["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_else(|| panic!("{index}")),
        )
        .unwrap();
        let rows = rows["skills"].as_array().unwrap();
        assert!(!rows.is_empty(), "{index}");
        assert!(
            rows.iter()
                .all(|row| row["domain"] != "open" && row["domain"] != "side"),
            "{index}"
        );

        for (prefix, name) in [("open", "lab-only"), ("side", "stray")] {
            let skill_md = format!("skill://domain/{prefix}/{name}/SKILL.md");
            let folder = format!("skill://domain/{prefix}/{name}");
            for (method, uri) in [
                ("skills/get", &skill_md),
                ("resources/read", &skill_md),
                ("resources/directory/read", &folder),
            ] {
                let answer = payload(&session.request(method, json!({ "uri": uri })).await);
                assert_eq!(
                    answer["error"]["code"].as_i64(),
                    Some(-32602),
                    "{method} {uri}: {answer}"
                );
                assert!(
                    answer["error"]["message"]
                        .as_str()
                        .unwrap()
                        .starts_with("unknown skill"),
                    "{method} {uri}: {answer}"
                );
            }
        }
    }
}

// --- skill engrams, served beside folder skills ------------------------------

/// The skill engram `release-checks` at version 1.2.0: its body links its own
/// script, another engram by title and a picture outside its folder.
const RELEASE_CHECKS_MD: &str = "---\ntype: skill\ntitle: Release checks\npermalink: agent-skills/release-checks\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-12-01\nname: release-checks\ndescription: Runs the release checks before a tag.\nversion: 1.2.0\n---\n\n# Release checks\n\nRun [check](../assets/skills/release-checks/scripts/check.sh).\n\nSee [[Other Engram]] and ![pic](../assets/pic.png).\n";

/// The engram the skill links by title.
const OTHER_ENGRAM_MD: &str = "---\ntype: engram\ntitle: Other Engram\npermalink: other-engram\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-12-01\n---\n\n# Other Engram\n\nSome text.\n";

const CHECK_SH: &[u8] = b"#!/bin/sh\necho checking\n";

/// A skill engram named `name` with `extra` frontmatter lines, in the
/// default folder.
fn skill_engram_md(name: &str, extra: &str) -> String {
    format!(
        "---\ntype: skill\ntitle: {name}\npermalink: agent-skills/{name}\ntags:\n  - eng\nstatus: stable\nrecorded_at: 2026-12-01\nname: {name}\nversion: 1.0.0\n{extra}---\n\n# {name}\n\nDo it.\n"
    )
}

impl Harness {
    /// A harness whose domain `eng` holds `files` (domain-relative path,
    /// bytes) before the first sync, decided "serve everything".
    async fn with_eng_files(files: &[(&str, &[u8])]) -> Harness {
        Harness::with_eng_files_serving(files, None).await
    }

    /// [`Harness::with_eng_files`] with `skills.serve` set as well.
    async fn with_eng_files_serving(
        files: &[(&str, &[u8])],
        skills_serve: Option<&str>,
    ) -> Harness {
        Harness::build_with(&["eng"], false, skills_serve, |root, cfg| {
            let dir = root.join("eng");
            for (path, bytes) in files {
                let abs = dir.join(path);
                std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
                std::fs::write(abs, bytes).unwrap();
            }
            cfg.domains.get_mut("eng").unwrap().provision =
                Some(crystalline_core::config::Provision::all());
        })
        .await
    }

    /// `eng` with the skill engram `release-checks`, its script, the engram it
    /// links and the picture it shows.
    async fn with_release_checks() -> Harness {
        Harness::with_eng_files(&[
            (
                "agent-skills/release-checks.md",
                RELEASE_CHECKS_MD.as_bytes(),
            ),
            ("assets/skills/release-checks/scripts/check.sh", CHECK_SH),
            ("other.md", OTHER_ENGRAM_MD.as_bytes()),
            ("assets/pic.png", &[0x89, b'P', b'N', b'G', 0, 1]),
        ])
        .await
    }
}

/// The bytes `resources/read` returns for `uri`.
async fn read_bytes(peer: &Peer<RoleClient>, uri: &str) -> Vec<u8> {
    let read = peer
        .read_resource(ReadResourceRequestParams::new(uri.to_string()))
        .await
        .unwrap();
    match &read.contents[0] {
        ResourceContents::TextResourceContents { text, .. } => text.as_bytes().to_vec(),
        ResourceContents::BlobResourceContents { blob, .. } => BASE64.decode(blob).unwrap(),
        other => panic!("unexpected contents for {uri}: {other:?}"),
    }
}

/// The URIs of the domain skills `skills/list` serves.
async fn domain_skill_uris(peer: &Peer<RoleClient>) -> Vec<String> {
    peer.list_all_skills()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.uri)
        .filter(|uri| uri.starts_with("skill://domain/"))
        .collect()
}

/// A skill engram is listed under its domain with its version, its generated
/// `SKILL.md` and its files, and every digest is the sha256 of the bytes a
/// read returns; a file's digest is the one its attachment row records.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_list_serves_a_skill_engram_with_matching_digests() {
    let h = Harness::with_release_checks().await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let skills = peer.list_all_skills().await.unwrap();
    rmcp::model::validate_skills(&skills).unwrap();
    let skill = skills
        .iter()
        .find(|s| s.uri == "skill://domain/eng/release-checks/SKILL.md")
        .unwrap_or_else(|| panic!("the skill engram is listed: {skills:?}"));
    let front = serde_json::to_value(&skill.frontmatter).unwrap();
    assert_eq!(front["metadata"]["version"], "1.2.0", "{front}");
    let SkillResources::Files(files) = &skill.resources else {
        panic!("a skill engram lists its files: {skill:?}")
    };
    assert_eq!(
        files.iter().map(|f| f.uri.as_str()).collect::<Vec<_>>(),
        [
            "skill://domain/eng/release-checks/SKILL.md",
            "skill://domain/eng/release-checks/scripts/check.sh"
        ]
    );
    for file in files {
        let bytes = read_bytes(peer, &file.uri).await;
        let digest = format!("sha256:{}", crystalline_core::provision::sha256_hex(&bytes));
        assert_eq!(file.digest, digest, "{}", file.uri);
        file.verify(&bytes)
            .unwrap_or_else(|e| panic!("{}: {e}", file.uri));
    }
    let row = h
        .engine
        .attachment_list("eng")
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.path == "assets/skills/release-checks/scripts/check.sh")
        .unwrap();
    assert_eq!(files[1].digest, format!("sha256:{}", row.sha256));
}

/// The served `SKILL.md` carries only the skill keys, its own-folder link is
/// relative to the skill, an engram link is that engram's address and a link
/// to another asset is that asset's address.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_served_skill_md_has_rewritten_links_and_no_engram_keys() {
    let h = Harness::with_release_checks().await;
    let (client, _s) = h.connect().await;
    let md = String::from_utf8(
        read_bytes(client.peer(), "skill://domain/eng/release-checks/SKILL.md").await,
    )
    .unwrap();
    assert!(md.contains("[check](scripts/check.sh)"), "{md}");
    assert!(md.contains("crystalline://eng/other-engram"), "{md}");
    assert!(md.contains("crystalline://eng/assets/pic.png"), "{md}");
    let front = crystalline_core::served_skill::skill_frontmatter(&md).unwrap();
    let keys: Vec<&str> = front.keys().map(String::as_str).collect();
    for engram_key in [
        "type",
        "title",
        "permalink",
        "tags",
        "status",
        "recorded_at",
    ] {
        assert!(!keys.contains(&engram_key), "{engram_key} in {md}");
    }
    assert_eq!(front["name"], "release-checks");
}

/// A skill engram with no description, one retired and one whose `valid_to`
/// has passed are not served; a finished one beside them is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfinished_or_retired_skill_engram_is_not_listed() {
    let unfinished = skill_engram_md("unfinished", "");
    let retired = skill_engram_md("retired", "description: Old.\n")
        .replace("status: stable", "status: retired");
    let expired = skill_engram_md("expired", "description: Gone.\nvalid_to: 2000-01-01\n");
    let fine = skill_engram_md("fine", "description: Still here.\n");
    let h = Harness::with_eng_files(&[
        ("agent-skills/unfinished.md", unfinished.as_bytes()),
        ("agent-skills/retired.md", retired.as_bytes()),
        ("agent-skills/expired.md", expired.as_bytes()),
        ("agent-skills/fine.md", fine.as_bytes()),
    ])
    .await;
    let (client, _s) = h.connect().await;
    assert_eq!(
        domain_skill_uris(client.peer()).await,
        ["skill://domain/eng/fine/SKILL.md"]
    );
}

/// A renamed skill engram is served under its new name with the files that
/// moved along, and the old name is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_skill_is_served_under_its_new_name_with_its_files() {
    let h = Harness::with_release_checks().await;
    h.engine
        .edit_engram(&crystalline_service::params::EditParams {
            identifier: "agent-skills/release-checks".to_string(),
            domain: "eng".to_string(),
            operation: "set_frontmatter".to_string(),
            key: Some("name".to_string()),
            value: Some("tag-checks".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    assert_eq!(
        domain_skill_uris(peer).await,
        ["skill://domain/eng/tag-checks/SKILL.md"]
    );
    assert_eq!(
        read_bytes(peer, "skill://domain/eng/tag-checks/scripts/check.sh").await,
        CHECK_SH
    );
}

/// A skill engram moved to another folder of its domain keeps its name, so it
/// is served as before, its files with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_engram_moved_within_its_domain_is_still_served_with_its_files() {
    let h = Harness::with_release_checks().await;
    h.engine
        .move_engram(
            &crystalline_service::params::MoveParams {
                identifier: "agent-skills/release-checks".to_string(),
                domain: "eng".to_string(),
                destination: "ops/release-checks.md".to_string(),
                destination_domain: None,
                permalink: None,
                update_links: None,
            },
            &crystalline_service::Scope::Unrestricted,
        )
        .await
        .unwrap();
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    assert_eq!(
        domain_skill_uris(peer).await,
        ["skill://domain/eng/release-checks/SKILL.md"]
    );
    assert_eq!(
        read_bytes(peer, "skill://domain/eng/release-checks/scripts/check.sh").await,
        CHECK_SH
    );
}

/// A skill engram in a domain the caller may not read is not listed and does
/// not read, exactly like a folder skill there; its reader is served it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_engram_in_a_domain_the_caller_cannot_read_is_not_listed() {
    let h = lab_harness().await;
    let keeper = crate::support::McpTestSession::open(
        &h.addr,
        Some(&h.auth.issue_mcp_token("keeper", "t").await.unwrap().token),
    )
    .await;
    let stranger = crate::support::McpTestSession::open(
        &h.addr,
        Some(&h.auth.issue_mcp_token("out", "t").await.unwrap().token),
    )
    .await;
    let uri = "skill://domain/lab/lab-checks/SKILL.md";
    let kept = payload(&keeper.request("skills/list", json!({})).await);
    assert!(kept.to_string().contains(uri), "{kept}");
    let read = payload(
        &keeper
            .request("resources/read", json!({ "uri": uri }))
            .await,
    );
    assert!(read["result"]["contents"].is_array(), "{read}");

    let listed = payload(&stranger.request("skills/list", json!({})).await);
    assert!(listed["result"]["skills"].is_array(), "{listed}");
    assert!(!listed.to_string().contains("lab-checks"), "{listed}");
    for method in ["skills/get", "resources/read"] {
        let answer = payload(&stranger.request(method, json!({ "uri": uri })).await);
        assert_eq!(
            answer["error"]["code"].as_i64(),
            Some(-32602),
            "{method}: {answer}"
        );
    }
}

/// The `skills` tool indexes a skill engram with its domain and version and
/// reads its generated `SKILL.md` and one of its files, as it does a folder
/// skill.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_skills_tool_indexes_and_reads_a_skill_engram() {
    let h = Harness::with_release_checks().await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let index: Value =
        serde_json::from_str(&call_text(peer, "skills", json!({})).await.unwrap()).unwrap();
    let row = index["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "release-checks")
        .unwrap_or_else(|| panic!("{index}"));
    assert_eq!(
        (row["domain"].as_str(), row["version"].as_str()),
        (Some("eng"), Some("1.2.0")),
        "{row}"
    );
    let md = call_text(peer, "skills", json!({ "name": "release-checks" }))
        .await
        .unwrap();
    assert!(md.contains("name: release-checks"), "{md}");
    let script = call_text(
        peer,
        "skills",
        json!({ "name": "release-checks", "file": "scripts/check.sh" }),
    )
    .await
    .unwrap();
    assert_eq!(script.as_bytes(), CHECK_SH);
}

/// `resources/directory/read` lists a skill engram's folder: the generated
/// `SKILL.md` beside its files, and a subfolder as a directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_engrams_directory_lists_its_files() {
    let h = Harness::with_release_checks().await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let root = peer
        .read_resource_directory(ReadResourceDirectoryRequestParams::new(
            "skill://domain/eng/release-checks",
        ))
        .await
        .unwrap();
    let got: Vec<&str> = root.resources.iter().map(|r| r.uri.as_str()).collect();
    assert_eq!(
        got,
        [
            "skill://domain/eng/release-checks/SKILL.md",
            "skill://domain/eng/release-checks/scripts"
        ]
    );
    let scripts = peer
        .read_resource_directory(ReadResourceDirectoryRequestParams::new(
            "skill://domain/eng/release-checks/scripts",
        ))
        .await
        .unwrap();
    assert_eq!(
        scripts.resources[0].uri,
        "skill://domain/eng/release-checks/scripts/check.sh"
    );
}

/// With `skills.serve: false` a skill engram is not reachable: the `skills`
/// tool knows only the built-ins, `resources/read` answers its uri as
/// unknown, and `resources/directory/read` and `skills/get` are refused
/// (the extension is not declared, so rmcp answers before our handler).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_skill_engram_is_not_reachable_while_skills_serve_is_off() {
    let h = Harness::with_eng_files_serving(
        &[
            (
                "agent-skills/release-checks.md",
                RELEASE_CHECKS_MD.as_bytes(),
            ),
            ("assets/skills/release-checks/scripts/check.sh", CHECK_SH),
        ],
        Some("false"),
    )
    .await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let index = call_text(peer, "skills", json!({})).await.unwrap();
    assert!(!index.contains("release-checks"), "{index}");
    let uri = "skill://domain/eng/release-checks/SKILL.md";
    let err = peer
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains(&format!("unknown skill '{uri}'")), "{err}");
    assert!(
        peer.read_resource_directory(ReadResourceDirectoryRequestParams::new(
            "skill://domain/eng/release-checks"
        ))
        .await
        .is_err()
    );
    assert!(
        peer.get_skill(GetSkillRequestParams::new(uri))
            .await
            .is_err()
    );
}

/// A skill engram whose folder holds more files than a skill may carry is
/// not served: neither listed nor read. The control below the limit is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_over_limit_skill_engram_is_not_served() {
    let small = RELEASE_CHECKS_MD
        .replace("release-checks", "small")
        .replace("Release checks", "Small");
    let mut files: Vec<(String, Vec<u8>)> = vec![
        (
            "agent-skills/release-checks.md".to_string(),
            RELEASE_CHECKS_MD.as_bytes().to_vec(),
        ),
        ("agent-skills/small.md".to_string(), small.into_bytes()),
        (
            "assets/skills/small/scripts/check.sh".to_string(),
            CHECK_SH.to_vec(),
        ),
    ];
    let over = crystalline_core::served_skill::SKILL_FILE_LIMIT + 1;
    for i in 0..over {
        files.push((
            format!("assets/skills/release-checks/f{i}.txt"),
            b"x".to_vec(),
        ));
    }
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    let h = Harness::with_eng_files(&refs).await;
    let (client, _s) = h.connect().await;
    let peer = client.peer();
    let uris = domain_skill_uris(peer).await;
    assert_eq!(uris, ["skill://domain/eng/small/SKILL.md"], "{uris:?}");
    let uri = "skill://domain/eng/release-checks/SKILL.md";
    let err = peer
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains(&format!("unknown skill '{uri}'")), "{err}");
}

/// The variables [`StateEnv`] points at a temp folder.
const STATE_ENV_VARS: [&str; 2] = ["XDG_STATE_HOME", "APPDATA"];

/// Points the process's state folder at `home` and puts the old values
/// back on drop, so under `cargo test` the change does not outlive the test.
struct StateEnv {
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl StateEnv {
    fn new(home: &std::path::Path) -> StateEnv {
        let previous = STATE_ENV_VARS
            .iter()
            .map(|v| (*v, std::env::var_os(v)))
            .collect();
        // SAFETY: under nextest the test has its process to itself. Under
        // `cargo test` other tests of this binary run alongside; none of
        // them reads these variables (no test under tests/mcp/ resolves the
        // state folder), std's own reads share the environment lock, and
        // the values are restored on drop, so nothing outlives the test.
        unsafe {
            std::env::set_var("XDG_STATE_HOME", home.join("state"));
            std::env::set_var("APPDATA", home.join("roaming"));
        }
        StateEnv { previous }
    }
}

impl Drop for StateEnv {
    fn drop(&mut self) {
        for (var, value) in &self.previous {
            // SAFETY: as in `StateEnv::new`.
            unsafe {
                match value {
                    Some(v) => std::env::set_var(var, v),
                    None => std::env::remove_var(var),
                }
            }
        }
    }
}

/// A receipt with one user row for `harness`, in the shape the cli writes.
fn write_install_receipt(path: &std::path::Path, harness: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!(
            r#"{{"format": 1, "installs": [{{"harness": "{harness}", "scope": "user", "version": "0.38.0", "parts": {{"mcp": true, "hooks": true, "skills": true}}, "skills": [], "skills_delivery": "files"}}]}}"#
        ),
    )
    .unwrap();
}

/// The stored `skills_list_seen_at` of the receipt's first row.
fn list_seen_at(path: &std::path::Path) -> Option<String> {
    let value: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    value["installs"][0]["skills_list_seen_at"]
        .as_str()
        .map(str::to_string)
}

/// A harness that has its skill files is served an empty `skills/list`, and
/// the request is still recorded: asking for the list is the evidence that
/// the harness reads skills over MCP, whatever the list holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_surface_still_records_the_list_request() {
    let h = Harness::new(&["eng"]).await;
    let receipt = h._tmp.path().join("state").join("installs.json");
    write_install_receipt(&receipt, "claude-code");
    let recorder =
        SkillsListRecorder::new(crystalline_core::HarnessKind::ClaudeCode, receipt.clone());
    let verified = HarnessGate {
        hook_installed: true,
        onboarding_verified: true,
        ..HarnessGate::default()
    };
    let (client, _server) = h.connect_recording(verified, recorder).await;

    assert!(client.peer().list_all_skills().await.unwrap().is_empty());
    // The record runs on a thread of its own.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while list_seen_at(&receipt).is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the skills/list request was never recorded"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The daemon's HTTP endpoint has no bridge and so no recorder: a
/// `skills/list` over HTTP is answered and leaves the receipt alone, both
/// the one in the engine's state folder and the one the process's own state
/// folder names, where a recorder built the way `crystalline mcp` builds
/// one would write. Only a `crystalline mcp` process knows which harness
/// asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_http_session_records_nothing() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let env_home = tempfile::tempdir().unwrap();
    // The process's state folder is the temp folder until the guard drops,
    // so a regression writes there and never reaches the developer's own
    // receipt.
    let _env = StateEnv::new(env_home.path());
    let env_receipt = crystalline_core::provision::install_receipt_path().unwrap();
    assert!(
        env_receipt.starts_with(env_home.path()),
        "the env state folder is the temp folder: {}",
        env_receipt.display()
    );
    write_install_receipt(&env_receipt, "claude-code");
    let env_before = std::fs::read(&env_receipt).unwrap();

    let h = Harness::new(&["eng"]).await;
    let receipt = h._tmp.path().join("state").join("installs.json");
    write_install_receipt(&receipt, "claude-code");
    let before = std::fs::read(&receipt).unwrap();
    let auth = Arc::new(
        crystalline_service::rest::AuthStore::open(&h._tmp.path().join("web-auth.db"))
            .await
            .unwrap(),
    );
    let sessions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let router =
        crystalline_service::daemon::http_router(h.engine.clone(), sessions, &[], auth, None)
            .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let body = r#"{"jsonrpc":"2.0","id":1,"method":"skills/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#;
    let request = format!(
        "POST / HTTP/1.1\r\n\
         Host: 127.0.0.1\r\n\
         Content-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\n\
         MCP-Protocol-Version: 2026-07-28\r\n\
         Mcp-Method: skills/list\r\n\
         Connection: close\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read_to_end(&mut raw),
    )
    .await;
    let raw = String::from_utf8_lossy(&raw);
    assert!(raw.starts_with("HTTP/1.1 200 OK"), "{raw}");
    assert!(
        raw.contains("skill://builtin/crystalline-routing/SKILL.md"),
        "{raw}"
    );

    // Give a stray record thread the time the stdio test waits for one.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        std::fs::read(&receipt).unwrap(),
        before,
        "the receipt is untouched"
    );
    assert_eq!(
        std::fs::read(&env_receipt).unwrap(),
        env_before,
        "the receipt in the env state folder is untouched"
    );
}

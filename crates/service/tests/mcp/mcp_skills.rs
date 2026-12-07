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

use crystalline_core::config::{DomainEntry, GlobalConfig, ResponseFormat, ServiceConfig};
use crystalline_index::TursoStore;
use crystalline_service::Engine;
use crystalline_service::mcp::{HarnessGate, McpServer};
use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequestParams, GetPromptRequestParams, GetSkillRequestParams,
    ReadResourceRequestParams, SkillResources,
};
use rmcp::service::{Peer, RunningService};
use serde_json::{Value, json};
use tokio::sync::Mutex;

/// Every skill this binary ships, in served order.
const SKILL_NAMES: [&str; 7] = [
    "crystalline-routing",
    "crystalline-capture",
    "crystalline-schema",
    "crystalline-collaboration",
    "crystalline-provisioning",
    "crystalline-presentation",
    "crystalline-intelligence",
];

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
        let names: Vec<&str> = domains.iter().map(|(d, _)| *d).collect();
        Harness::build_with(&names, false, None, |root, cfg| {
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
            Engine::new(Arc::new(Mutex::new(store)), cfg, None, Some(config_path))
                .with_token_store_dir(token_store)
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
    assert_eq!(names, SKILL_NAMES, "every shipped skill is indexed");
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
    for name in SKILL_NAMES {
        assert!(err.contains(name), "{name} missing from: {err}");
    }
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
    let expected: Vec<String> = SKILL_NAMES
        .iter()
        .map(|n| format!("skill://{n}/SKILL.md"))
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
            "skill://crystalline-capture/SKILL.md",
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
        SKILL_NAMES.len()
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
/// unverified hook keeps the tool, the seven resources and the two prompts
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
        })
        .await;
    let peer = client.peer();

    assert!(
        tool_names(peer).await.contains(&"skills".to_string()),
        "the skills tool stays listed"
    );
    let resources = peer.list_resources(Default::default()).await.unwrap();
    let uris: Vec<&str> = resources.resources.iter().map(|r| r.uri.as_str()).collect();
    let expected: Vec<String> = SKILL_NAMES
        .iter()
        .map(|n| format!("skill://{n}/SKILL.md"))
        .collect();
    assert_eq!(uris.len(), 7, "all seven skill resources stay listed");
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
    assert_eq!(
        peer.list_resources(Default::default())
            .await
            .unwrap()
            .resources
            .len(),
        SKILL_NAMES.len()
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

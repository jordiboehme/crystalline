//! The gates of an agent of the loops (0.35.0, spec D2 and D3), over the
//! production router: an agent token works only during a run of its loop.
//!
//! - Outside a live lease of its loop an MCP session reaches the handshake,
//!   the tool list and the `skills` tool, and nothing else.
//! - Inside one the server refuses what a run's prompt forbids.
//! - The session is bound to one loop (the run-loop header, or the agent's
//!   only loop), and a write is noted only in the lease of the loop the call
//!   belongs to.
//! - With `auth.mcp` off an agent token opens nothing and says why.

use crystalline_service::params::{DiscussParams, WriteReflectionParams};
use crystalline_service::rest::{AGENTS_NEED_AUTH_MCP, AgentLoops};
use crystalline_service::{ReflectionCaller, Scope};
use serde_json::{Value, json};

use crate::fixture::{Options, RemoteServer, engram};
use crate::support::raw_post;

/// The revision whose requests carry their own `_meta` and need no session.
const ERA: &str = "2026-07-28";

const PAGE: &str = "# D\n\n## Night deploys\n<!-- r:aaaa1111 -->\n\nDeploys run at night.\n";

/// Add the agent `name` running `loops` and answer its token.
async fn agent(server: &RemoteServer, name: &str, loops: AgentLoops) -> String {
    let (_, issued) = server
        .auth
        .add_agent(name, None, loops, "boss", "", 30 * 86_400)
        .await
        .unwrap();
    issued.token
}

/// Give `open` work for both loops: a mechanical evolve finding (V103) and a
/// Reflection thread waiting for the agent.
async fn work_for_both_loops(server: &RemoteServer) {
    evolve_work(server, "open").await;
    reflect_work(server, "open").await;
}

/// Two engrams that make a mechanical evolve finding (V103).
fn summary_pair() -> [(&'static str, String); 2] {
    [
        (
            "summary-doc.md",
            engram(
                "Summary doc",
                "summary-doc",
                "The distilled version of the migration write-up.\n\n- summarizes [[Full text doc]]\n- [context] written after the migration closed",
            ),
        ),
        (
            "full-text-doc.md",
            engram(
                "Full text doc",
                "full-text-doc",
                "The full migration write-up with the shard tables.\n\n- [context] the source the summary was cut from\n- [lesson] keep the tables out of the summary",
            ),
        ),
    ]
}

/// Give `domain` a mechanical evolve finding (V103), so evolve is due there.
async fn evolve_work(server: &RemoteServer, domain: &str) {
    for (rel, text) in summary_pair() {
        std::fs::write(server.file(domain, rel), text).unwrap();
    }
    server.engine.sync(None).await.unwrap();
}

/// Turn `domain`'s Reflection on with a page and a thread waiting for the
/// agent, so reflect is due there.
async fn reflect_work(server: &RemoteServer, domain: &str) {
    let manifest = server.file(domain, "MANIFEST.md");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        text.replace("status: stable\n", "status: stable\nreflection: on\n"),
    )
    .unwrap();
    server.engine.sync(None).await.unwrap();
    page_and_thread(server, domain).await;
}

/// The page `d.md` on `domain`, whose Reflection is on, and a person's thread
/// on it that waits for the agent.
async fn page_and_thread(server: &RemoteServer, domain: &str) {
    server
        .engine
        .write_reflection(
            &WriteReflectionParams {
                domain: domain.into(),
                path: "d.md".into(),
                markdown: Some(PAGE.into()),
                ..Default::default()
            },
            &ReflectionCaller::agent(Scope::Unrestricted, "claude-code", false),
        )
        .await
        .unwrap();
    server
        .engine
        .discuss(
            &DiscussParams {
                domain: domain.into(),
                action: Some("open".into()),
                path: Some("d.md".into()),
                section: Some("aaaa1111".into()),
                text: Some("Still true?".into()),
                ..Default::default()
            },
            &ReflectionCaller::person(Scope::Unrestricted, "keeper"),
        )
        .await
        .unwrap();
}

/// Take the lease of `lp` on `open` with the agent token `token`, over the
/// ctl route as a runner does: the lease token.
async fn take(server: &RemoteServer, token: &str, lp: &str) -> String {
    take_on(server, token, lp, "open").await
}

/// [`take`] on `domain`.
async fn take_on(server: &RemoteServer, token: &str, lp: &str, domain: &str) -> String {
    let (code, reply) = server
        .ctl(
            Some(token),
            json!({ "v": 1, "cmd": "automation_lease_take", "loop": lp, "domain": domain, "runner": "cron" }),
        )
        .await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["ok"], true, "{reply}");
    reply["data"]["token"].as_str().unwrap().to_string()
}

/// The paths the lease of `lp` on `open` has noted, sorted.
async fn noted(server: &RemoteServer, lp: &str) -> Vec<String> {
    let store = server.engine.store();
    let store = store.lock().await;
    let id = store.domain_id("open").await.unwrap().unwrap();
    let mut written = store
        .automation_lease(id, lp)
        .await
        .unwrap()
        .expect("the lease is held")
        .written;
    written.sort();
    written
}

/// One modern-era MCP request with the agent token, and with the run-loop
/// header when `run_loop` names one: the raw HTTP answer.
async fn mcp(
    server: &RemoteServer,
    method: &str,
    mut params: Value,
    token: &str,
    run_loop: Option<&str>,
) -> String {
    let name = params
        .get("name")
        .or_else(|| params.get("uri"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": ERA,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "agent-gates-test", "version": "0.0.0" },
    });
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
    let mut headers: Vec<(&str, &str)> =
        vec![("MCP-Protocol-Version", ERA), ("Mcp-Method", method)];
    if let Some(name) = name.as_deref() {
        headers.push(("Mcp-Name", name));
    }
    if let Some(lp) = run_loop {
        headers.push(("X-Crystalline-Run-Loop", lp));
    }
    raw_post(&server.addr, &body, &headers, Some(token)).await
}

/// The JSON-RPC payload of a raw answer.
fn payload(raw: &str) -> Value {
    let line = raw
        .lines()
        .find(|l| l.starts_with("data: "))
        .unwrap_or_else(|| panic!("no SSE data line in:\n{raw}"));
    serde_json::from_str(line.trim_start_matches("data: ")).unwrap()
}

/// A tool call: `Ok` with its first text block, or `Err` with the refusal
/// (a tool error or a JSON-RPC error).
async fn call(
    server: &RemoteServer,
    token: &str,
    tool: &str,
    args: Value,
    run_loop: Option<&str>,
) -> Result<String, String> {
    let raw = mcp(
        server,
        "tools/call",
        json!({ "name": tool, "arguments": args }),
        token,
        run_loop,
    )
    .await;
    let payload = payload(&raw);
    if let Some(message) = payload["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    let text = payload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if payload["result"]["isError"] == true {
        return Err(text);
    }
    Ok(text)
}

/// **Outside a run an agent reaches the handshake, the tool list and its
/// skills, and nothing else.** A tool call, an attachment and a prompt are
/// refused with a sentence that says why; a skill resource is read. Once its
/// runner takes the lease the same calls go through, and once the lease is
/// given back they are refused again: decided on every call.
#[tokio::test]
async fn outside_a_run_an_agent_reaches_the_handshake_the_tool_list_and_its_skills() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let token = agent(&server, "writer", AgentLoops::Evolve).await;

    // The legacy handshake opens a session.
    let opened = server
        .http
        .post(format!("http://{}/", server.addr))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .bearer_auth(&token)
        .body(crate::support::initialize_body_as("agent-gates-test"))
        .send()
        .await
        .unwrap();
    assert_eq!(opened.status(), 200);

    let listed = payload(&mcp(&server, "tools/list", json!({}), &token, None).await);
    assert!(
        listed["result"]["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty()),
        "{listed}"
    );
    let skills = call(&server, &token, "skills", json!({}), None).await;
    assert!(skills.is_ok(), "{skills:?}");
    let skill = payload(
        &mcp(
            &server,
            "resources/read",
            json!({ "uri": "skill://crystalline-intelligence/SKILL.md" }),
            &token,
            None,
        )
        .await,
    );
    assert!(skill["result"]["contents"].is_array(), "{skill}");

    let read = call(
        &server,
        &token,
        "read_engram",
        json!({ "domain": "open", "identifier": "open-note" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(read.contains("An agent works only during a run"), "{read}");
    let asset = payload(
        &mcp(
            &server,
            "resources/read",
            json!({ "uri": "crystalline://open/assets/shot.png" }),
            &token,
            None,
        )
        .await,
    );
    assert!(
        asset["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("An agent reads only during a run")),
        "{asset}"
    );
    let prompt = payload(
        &mcp(
            &server,
            "prompts/get",
            json!({ "name": "crystalline-onboarding" }),
            &token,
            None,
        )
        .await,
    );
    assert!(
        prompt["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("An agent reads only during a run")),
        "{prompt}"
    );

    // During the run the read goes through.
    work_for_both_loops(&server).await;
    let lease = take(&server, &token, "evolve").await;
    let read = call(
        &server,
        &token,
        "read_engram",
        json!({ "domain": "open", "identifier": "open-note" }),
        None,
    )
    .await;
    assert!(read.is_ok_and(|text| text.contains("vent driver")));

    // The lease given back, the agent is outside again.
    let (_, released) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "automation_lease_release", "loop": "evolve", "domain": "open", "token": lease }),
        )
        .await;
    assert_eq!(released["ok"], true, "{released}");
    let read = call(
        &server,
        &token,
        "read_engram",
        json!({ "domain": "open", "identifier": "open-note" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(read.contains("An agent works only during a run"), "{read}");
}

/// **Inside a run the server refuses what a run's prompt forbids**: every
/// tool of the prompt's `disallowed_tools`, the `write_reflection` action
/// `delete_asset` and any `overwrite: true`, while the run's own work goes
/// through and is noted in its lease.
#[tokio::test]
async fn inside_a_run_the_server_refuses_what_a_runs_prompt_forbids() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let token = agent(&server, "writer", AgentLoops::Evolve).await;
    work_for_both_loops(&server).await;
    take(&server, &token, "evolve").await;

    let written = call(
        &server,
        &token,
        "write_engram",
        json!({ "domain": "open", "title": "Run Fix", "content": "- [fact] fixed" }),
        None,
    )
    .await;
    assert!(written.is_ok(), "{written:?}");
    assert_eq!(noted(&server, "evolve").await, ["run-fix.md"]);

    for tool in crystalline_core::automation::HEADLESS_DISALLOWED_TOOLS {
        let refused = call(&server, &token, tool, json!({ "domain": "open" }), None)
            .await
            .unwrap_err();
        assert!(
            refused.contains(&format!("A run may not call {tool}")),
            "{tool}: {refused}"
        );
    }
    let refused = call(
        &server,
        &token,
        "write_engram",
        json!({ "domain": "open", "title": "Run Fix", "content": "- [fact] again", "overwrite": true }),
        None,
    )
    .await
    .unwrap_err();
    assert!(refused.contains("overwrite: true"), "{refused}");
    let refused = call(
        &server,
        &token,
        "write_reflection",
        json!({ "domain": "open", "action": "delete_asset", "path": "assets/pic.png" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(refused.contains("delete_asset"), "{refused}");
    // Nothing a refused call names was touched.
    assert!(server.file("open", "open-note.md").exists());
    assert_eq!(noted(&server, "evolve").await, ["run-fix.md"]);
}

/// **A session is bound to one loop, and a write is noted only in that
/// loop's lease.** An agent with both loops holds both leases on one domain:
/// without the header each write lands in the lease of the loop it belongs
/// to (an engram in evolve's, a Reflection file in reflect's), with the
/// header every write is noted in the lease of the named loop only, an
/// engram a reflect run changes included. A header naming no loop, or a loop the agent does not run, is
/// refused.
#[tokio::test]
async fn a_write_is_noted_only_in_the_lease_of_its_loop() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    let curator = agent(&server, "curator", AgentLoops::Reflect).await;
    work_for_both_loops(&server).await;
    take(&server, &nightly, "evolve").await;
    take(&server, &nightly, "reflect").await;

    // Unbound: each write in its own loop's lease.
    call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "open", "title": "Unbound Fix", "content": "- [fact] fixed" }),
        None,
    )
    .await
    .unwrap();
    call(
        &server,
        &nightly,
        "write_reflection",
        json!({ "domain": "open", "action": "write_asset", "path": "assets/flow.svg", "content": "<svg xmlns=\"http://www.w3.org/2000/svg\"/>" }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(noted(&server, "evolve").await, ["unbound-fix.md"]);
    assert_eq!(
        noted(&server, "reflect").await,
        ["reflections/assets/flow.svg"]
    );

    // Bound to reflect: the write is the reflect run's, though the agent
    // holds the evolve lease there too.
    call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "open", "title": "Reflect Fix", "content": "- [fact] fixed" }),
        Some("reflect"),
    )
    .await
    .unwrap();
    assert_eq!(noted(&server, "evolve").await, ["unbound-fix.md"]);
    assert_eq!(
        noted(&server, "reflect").await,
        ["reflect-fix.md", "reflections/assets/flow.svg"]
    );
    // Bound to evolve: noted in evolve's lease only.
    call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "open", "title": "Evolve Fix", "content": "- [fact] fixed" }),
        Some("evolve"),
    )
    .await
    .unwrap();
    assert_eq!(
        noted(&server, "evolve").await,
        ["evolve-fix.md", "unbound-fix.md"]
    );
    assert_eq!(
        noted(&server, "reflect").await,
        ["reflect-fix.md", "reflections/assets/flow.svg"]
    );

    let refused = call(&server, &nightly, "skills", json!({}), Some("both"))
        .await
        .unwrap_err();
    assert!(refused.contains("'both' is neither"), "{refused}");
    let refused = call(&server, &curator, "skills", json!({}), Some("evolve"))
        .await
        .unwrap_err();
    assert!(
        refused.contains("does not run the evolve loop"),
        "{refused}"
    );
    // The reflect-only agent is bound to reflect without the header, and it
    // holds no lease of it: outside its run.
    let refused = call(
        &server,
        &curator,
        "read_engram",
        json!({ "domain": "open", "identifier": "open-note" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("An agent works only during a run"),
        "{refused}"
    );
}

/// **A run of one loop does not open the other.** A session bound to
/// reflect, by the header, is outside its run while the agent holds only the
/// evolve lease.
#[tokio::test]
async fn a_lease_of_one_loop_does_not_open_a_session_bound_to_the_other() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    work_for_both_loops(&server).await;
    take(&server, &nightly, "evolve").await;
    let args = json!({ "domain": "open", "identifier": "open-note" });
    assert!(
        call(
            &server,
            &nightly,
            "read_engram",
            args.clone(),
            Some("evolve")
        )
        .await
        .is_ok()
    );
    assert!(
        call(&server, &nightly, "read_engram", args.clone(), None)
            .await
            .is_ok()
    );
    let refused = call(&server, &nightly, "read_engram", args, Some("reflect"))
        .await
        .unwrap_err();
    assert!(
        refused.contains("An agent works only during a run"),
        "{refused}"
    );
}

/// **An agent's take refuses what is not due**, over the ctl route as over
/// the engine: nothing due for its loop on the domain, and `force` does not
/// change that.
#[tokio::test]
async fn an_agent_takes_no_lease_where_nothing_is_due() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let token = agent(&server, "writer", AgentLoops::Evolve).await;
    for force in [false, true] {
        let (code, reply) = server
            .ctl(
                Some(&token),
                json!({ "v": 1, "cmd": "automation_lease_take", "loop": "evolve", "domain": "open", "runner": "cron", "force": force }),
            )
            .await;
        assert_eq!(code, 200, "{reply}");
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(
            reply["error"]
                .as_str()
                .is_some_and(|e| e.contains("Nothing is due for the evolve loop on 'open'")),
            "{reply}"
        );
    }
    // A loop the agent does not run is refused outright.
    let (_, reply) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "automation_lease_take", "loop": "reflect", "domain": "open", "runner": "cron" }),
        )
        .await;
    assert_eq!(reply["ok"], false, "{reply}");
}

/// **With `auth.mcp` off an agent token opens nothing, and says why**, at
/// the MCP door and at the ctl route alike: a `403` with the teaching
/// sentence and no challenge. The token is never looked up, so its last use
/// stays empty.
#[tokio::test]
async fn with_auth_mcp_off_an_agent_token_is_told_agents_need_it() {
    let server = RemoteServer::start(Options::OPEN).await;
    let token = agent(&server, "nightly", AgentLoops::Both).await;
    let (code, reply) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "automation_status", "loop": "evolve" }),
        )
        .await;
    assert_eq!(code, 403, "{reply}");
    assert_eq!(reply["error"], AGENTS_NEED_AUTH_MCP);

    let door = server
        .http
        .post(format!("http://{}/", server.addr))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .bearer_auth(&token)
        .body(crate::support::initialize_body_as("agent-gates-test"))
        .send()
        .await
        .unwrap();
    assert_eq!(door.status(), 403);
    assert!(door.headers().get("www-authenticate").is_none());
    let body: Value = door.json().await.unwrap();
    assert_eq!(body["error"], AGENTS_NEED_AUTH_MCP);

    let agent = server.auth.agent("nightly").await.unwrap().unwrap();
    assert_eq!(agent.tokens[0].last_used, None);
}

/// **Every agent call is logged** with the agent, the tool (or the ctl
/// verb), the domain it names and whether it was refused (a tool call at
/// INFO; a ctl verb at DEBUG, or WARN when refused): an MCP tool
/// call refused outside a run, one allowed inside, and a ctl verb.
#[tokio::test]
async fn every_agent_call_is_logged_with_the_agent_the_tool_and_the_domain() {
    let (logs, _guard) = crate::support::capture_logs();
    let server = RemoteServer::start(Options::TOKENS).await;
    let token = agent(&server, "writer", AgentLoops::Evolve).await;
    let args = json!({ "domain": "open", "identifier": "open-note" });
    call(&server, &token, "read_engram", args.clone(), None)
        .await
        .unwrap_err();
    work_for_both_loops(&server).await;
    take(&server, &token, "evolve").await;
    call(&server, &token, "read_engram", args, None)
        .await
        .unwrap();
    // A verb an agent token may not use: refused, and that stays a warning.
    let (code, reply) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "origin_status", "domain": "open" }),
        )
        .await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["ok"], false, "{reply}");
    let lines = logs.lines();
    let calls: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("INFO") && l.contains("agent tool call"))
        .collect();
    assert_eq!(calls.len(), 2, "{lines:#?}");
    for (line, refused) in calls.iter().zip([true, false]) {
        assert!(
            line.contains("agent=\"writer\"")
                && line.contains("tool=\"read_engram\"")
                && line.contains("domain=\"open\"")
                && line.contains(&format!("refused={refused}")),
            "{line}"
        );
    }
    // An allowed ctl verb is routine for a runner: DEBUG, not under the
    // default filter. A refused one stays a warning.
    assert!(
        lines.iter().any(|l| l.starts_with("DEBUG")
            && l.contains("agent ctl call")
            && l.contains("agent=\"writer\"")
            && l.contains("command=\"automation_lease_take\"")
            && l.contains("domain=\"open\"")),
        "{lines:#?}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("INFO") && l.contains("agent ctl call")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("WARN")
            && l.contains("agent ctl call")
            && l.contains("command=\"origin_status\"")
            && l.contains("refused=true")),
        "{lines:#?}"
    );
}

/// **A loop's work needs that loop's lease on that domain** (Important 1 of
/// the review, the controller's ruling). An agent with both loops and no
/// header is refused, with a sentence that says why:
/// (a) a Reflection write while it holds only the evolve lease;
/// (b) an `evolve_engrams` sweep while it holds only the reflect lease;
/// (c) an engram write on a domain it holds no lease on, while it holds
/// evolve on one and reflect on another.
/// Nothing is written, and the lease it holds notes nothing.
#[tokio::test]
async fn a_loops_work_needs_that_loops_lease_on_that_domain() {
    let server = RemoteServer::start_with(Options::TOKENS, &["beta", "gamma"]).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    evolve_work(&server, "open").await;
    reflect_work(&server, "open").await;
    reflect_work(&server, "beta").await;

    // (a) only the evolve lease on open.
    let evolve = take_on(&server, &nightly, "evolve", "open").await;
    let refused = call(
        &server,
        &nightly,
        "write_reflection",
        json!({ "domain": "open", "action": "write_asset", "path": "assets/flow.svg", "content": "<svg xmlns=\"http://www.w3.org/2000/svg\"/>" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("write_reflection is reflect work")
            && refused.contains("no live reflect lease on 'open'"),
        "{refused}"
    );
    assert!(!server.file("open", "reflections/assets/flow.svg").exists());
    let refused = call(
        &server,
        &nightly,
        "discuss",
        json!({ "domain": "open", "action": "list" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("no live reflect lease on 'open'"),
        "{refused}"
    );
    assert!(noted(&server, "evolve").await.is_empty());
    let (_, released) = server
        .ctl(
            Some(&nightly),
            json!({ "v": 1, "cmd": "automation_lease_release", "loop": "evolve", "domain": "open", "token": evolve }),
        )
        .await;
    assert_eq!(released["ok"], true, "{released}");

    // (b) only the reflect lease on open: the sweep stays evolve's work.
    take_on(&server, &nightly, "reflect", "open").await;
    let refused = call(
        &server,
        &nightly,
        "evolve_engrams",
        json!({ "domains": ["open"] }),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("no live evolve lease on 'open'"),
        "{refused}"
    );
    assert!(noted(&server, "reflect").await.is_empty());

    // (c) evolve on open and reflect on beta: no engram write on gamma.
    evolve_work(&server, "open").await;
    take_on(&server, &nightly, "evolve", "open").await;
    take_on(&server, &nightly, "reflect", "beta").await;
    let refused = call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "gamma", "title": "Gamma Fix", "content": "- [fact] no" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("no live evolve or reflect lease on 'gamma'"),
        "{refused}"
    );
    assert!(!server.file("gamma", "gamma-fix.md").exists());
    // On the domain it holds evolve on, the same write goes through.
    call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "open", "title": "Open Fix", "content": "- [fact] fixed" }),
        None,
    )
    .await
    .unwrap();
    assert_eq!(noted(&server, "evolve").await, ["open-fix.md"]);
}

/// **A lease on one domain opens no work on another** of the same loop: an
/// evolve lease on `open` refuses an engram write, an edit and an
/// `evolve_engrams` sweep naming `beta`, and a sweep that names no domain.
/// A read of `beta` is a read, within the run's read limit.
#[tokio::test]
async fn a_lease_on_one_domain_opens_no_work_on_another() {
    let server = RemoteServer::start_with(Options::TOKENS, &["beta"]).await;
    let writer = agent(&server, "writer", AgentLoops::Evolve).await;
    evolve_work(&server, "open").await;
    take(&server, &writer, "evolve").await;
    for (tool, args) in [
        (
            "write_engram",
            json!({ "domain": "beta", "title": "Beta Fix", "content": "- [fact] no" }),
        ),
        (
            "edit_engram",
            json!({ "domain": "beta", "identifier": "beta-note", "operation": "append", "content": "- [fact] no" }),
        ),
        ("evolve_engrams", json!({ "domains": ["beta"] })),
    ] {
        let refused = call(&server, &writer, tool, args, None).await.unwrap_err();
        assert!(
            refused.contains("no live evolve lease on 'beta'"),
            "{tool}: {refused}"
        );
    }
    let refused = call(&server, &writer, "evolve_engrams", json!({}), None)
        .await
        .unwrap_err();
    assert!(
        refused.contains("An agent names the domain of its run"),
        "{refused}"
    );
    assert!(server.file("open", "open-note.md").exists());
    assert!(
        call(
            &server,
            &writer,
            "evolve_engrams",
            json!({ "domains": ["open"] }),
            None
        )
        .await
        .is_ok()
    );
    let read = call(
        &server,
        &writer,
        "read_engram",
        json!({ "domain": "beta", "identifier": "beta-note" }),
        None,
    )
    .await;
    assert!(read.is_ok(), "{read:?}");
}

/// **The ungated lists show an agent outside a run no knowledge**: the
/// resource list holds the skills, the templates are the two address
/// shapes, the prompt list names prompts. No engram name or content, no
/// domain, no Reflection page.
#[tokio::test]
async fn the_lists_an_agent_reaches_outside_a_run_hold_no_knowledge() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let token = agent(&server, "writer", AgentLoops::Evolve).await;
    for method in ["resources/list", "resources/templates/list", "prompts/list"] {
        let raw = mcp(&server, method, json!({}), &token, None).await;
        let answer = payload(&raw);
        assert!(answer["result"].is_object(), "{method}: {answer}");
        let text = answer["result"].to_string();
        for knowledge in [
            "open-note",
            "vent",
            "lab-note",
            "Open Note",
            "\"lab\"",
            "platform",
        ] {
            assert!(
                !text.contains(knowledge),
                "{method} shows {knowledge}: {text}"
            );
        }
    }
    let resources = payload(&mcp(&server, "resources/list", json!({}), &token, None).await);
    assert!(
        resources["result"]["resources"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["uri"].as_str().is_some_and(|u| u.starts_with("skill://"))),
        "{resources}"
    );
}

/// **The run-domain header names a domain outside ASCII percent-encoded.**
/// The account holds evolve leases on `café` and `open`, and the header picks
/// the one the session works on: encoded as the runners write it, the
/// session writes into `café` and not into `open`.
#[tokio::test]
async fn an_encoded_run_domain_binds_the_session_to_a_domain_outside_ascii() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let root = server.file("open", "").parent().unwrap().join("cafe-root");
    std::fs::create_dir_all(&root).unwrap();
    server
        .engine
        .domain_add_local(Some("café"), Some(root.to_str().unwrap()))
        .await
        .unwrap();
    let boss = Scope::User {
        account: "boss".into(),
        admin: true,
    };
    for domain in ["café", "open"] {
        server
            .engine
            .automation_lease_take(
                crystalline_core::automation::Loop::Evolve,
                domain,
                "k8s",
                &boss,
            )
            .await
            .unwrap();
    }
    let token = server.token_for("boss").await;
    let header = crystalline_service::mcp::run_domain_header_value("café");
    assert_eq!(header, "caf%C3%A9");
    let write = |domain: &'static str| {
        let (server, token, header) = (&server, token.clone(), header.clone());
        async move {
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                "name": "write_engram",
                "arguments": { "domain": domain, "title": "Bound", "content": "- [fact] here" },
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": ERA,
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": { "name": "agent-gates-test", "version": "0.0.0" },
                },
            } })
            .to_string();
            let headers = [
                ("MCP-Protocol-Version", ERA),
                ("Mcp-Method", "tools/call"),
                ("Mcp-Name", "write_engram"),
                ("X-Crystalline-Run-Domain", header.as_str()),
                ("X-Crystalline-Run-Loop", "evolve"),
            ];
            payload(&raw_post(&server.addr, &body, &headers, Some(&token)).await)
        }
    };
    let kept_out = write("open").await;
    assert!(
        kept_out["result"]["isError"] == true || !kept_out["error"].is_null(),
        "{kept_out}"
    );
    assert!(!server.file("open", "bound.md").exists());
    let landed = write("café").await;
    assert_eq!(landed["result"]["isError"], false, "{landed}");
    assert!(root.join("bound.md").exists(), "{landed}");
}

/// **For an account the run-loop header only ever narrows** (Important 2 of
/// the review). An account holding only an evolve lease on `open` is limited
/// to that run (writes into `open`, no private `lab`); with
/// `X-Crystalline-Run-Loop: reflect` it holds no lease of its loop, so it
/// still reads like its run and writes nowhere, where before the fix it had
/// no limit at all.
#[tokio::test]
async fn for_an_account_the_loop_header_only_narrows() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let keeper = Scope::User {
        account: "keeper".into(),
        admin: false,
    };
    server
        .engine
        .automation_lease_take(
            crystalline_core::automation::Loop::Evolve,
            "open",
            "k8s",
            &keeper,
        )
        .await
        .unwrap();
    let token = server.token_for("keeper").await;
    let listed = |run_loop: Option<&'static str>| {
        let token = token.clone();
        let server = &server;
        async move {
            call(server, &token, "list_domains", json!({}), run_loop)
                .await
                .unwrap()
        }
    };
    for run_loop in [None, Some("evolve"), Some("reflect")] {
        let listed = listed(run_loop).await;
        assert!(listed.contains("\"open\""), "{run_loop:?}: {listed}");
        assert!(!listed.contains("\"lab\""), "{run_loop:?}: {listed}");
    }
    let refused = call(
        &server,
        &token,
        "write_engram",
        json!({ "domain": "open", "title": "Reflect Bound", "content": "- [fact] no" }),
        Some("reflect"),
    )
    .await;
    assert!(refused.is_err(), "{refused:?}");
    assert!(!server.file("open", "reflect-bound.md").exists());
    call(
        &server,
        &token,
        "write_engram",
        json!({ "domain": "open", "title": "Evolve Bound", "content": "- [fact] yes" }),
        Some("evolve"),
    )
    .await
    .unwrap();
}

/// **Outside a run an agent is served the built-in skills and nothing
/// else.** The `skills` tool and `skills/list` leave out the domain skill
/// `open` ships, and reading it as a resource or with `skills/get` is
/// refused with the run sentence, while a built-in still reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_outside_a_run_is_served_only_the_built_in_skills() {
    let server = RemoteServer::start(Options::TOKENS.with_open_skill()).await;
    let token = agent(&server, "writer", AgentLoops::Evolve).await;

    let index = call(&server, &token, "skills", json!({}), None)
        .await
        .unwrap();
    assert!(!index.contains("open-skill"), "{index}");
    let err = call(
        &server,
        &token,
        "skills",
        json!({ "name": "open-skill" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("no skill named 'open-skill'"), "{err}");
    let listed = payload(&mcp(&server, "skills/list", json!({}), &token, None).await);
    let listed = listed["result"]["skills"].as_array().unwrap();
    assert_eq!(listed.len(), 6, "the six built-ins, nothing else");
    assert!(
        listed
            .iter()
            .all(|s| s["uri"].as_str().unwrap().starts_with("skill://builtin/"))
    );
    let read = payload(
        &mcp(
            &server,
            "resources/read",
            json!({ "uri": "skill://domain/open/open-skill/SKILL.md" }),
            &token,
            None,
        )
        .await,
    );
    assert!(
        read["error"]["message"]
            .as_str()
            .unwrap()
            .contains("reads only during a run"),
        "{read}"
    );
    let get = payload(
        &mcp(
            &server,
            "skills/get",
            json!({ "uri": "skill://domain/open/open-skill/SKILL.md" }),
            &token,
            None,
        )
        .await,
    );
    // invalid_request, as `agent_read_refusal` answers.
    assert_eq!(get["error"]["code"].as_i64(), Some(-32600), "{get}");
    assert!(
        get["error"]["message"]
            .as_str()
            .unwrap()
            .contains("reads only during a run"),
        "{get}"
    );
    let builtin = payload(
        &mcp(
            &server,
            "resources/read",
            json!({ "uri": "skill://builtin/crystalline-routing/SKILL.md" }),
            &token,
            None,
        )
        .await,
    );
    assert!(builtin["result"]["contents"].is_array(), "{builtin}");

    // An account with the same domain in reach is served the domain skill.
    let index = server
        .engine
        .served_skills(&Scope::User {
            account: "out".into(),
            admin: false,
        })
        .await
        .unwrap();
    assert!(index.iter().any(|s| s.name == "open-skill"));
}

/// Write the skill engram `name` into `domain` as the machine owner.
async fn write_skill(server: &RemoteServer, domain: &str, name: &str) {
    server
        .engine
        .write_engram(&crystalline_service::params::WriteParams {
            path: None,
            base64: None,
            domain: domain.to_string(),
            title: name.to_string(),
            content: Some("## Steps\n\nRun the checks.".to_string()),
            folder: Some("agent-skills".to_string()),
            engram_type: Some("skill".to_string()),
            tags: vec![domain.to_string()],
            status: None,
            metadata: Some(json!({
                "name": name,
                "description": format!("The {name} skill."),
                "version": "1.0.0"
            })),
            overwrite: false,
            share_link: None,
            model: None,
            expected_checksum: None,
        })
        .await
        .unwrap();
}

/// Wait until `n` subscription streams are registered, each with its first
/// skill list recorded.
async fn wait_for_streams(server: &RemoteServer, n: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while server.engine.list_subscribers().seeded_len() != n {
        assert!(std::time::Instant::now() < deadline, "{n} streams");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

const LIST_CHANGED: &str = "notifications/resources/list_changed";

/// **Outside a run an agent is told about no skill over HTTP.** Its stream
/// is registered with the built-ins it is served, so a skill written into a
/// domain tells the keeper's stream (the control) and leaves the agent's
/// silent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_outside_a_run_is_never_told_about_a_skill() {
    let server = RemoteServer::start(Options::TOKENS.with_open_skill()).await;
    let agent_token = agent(&server, "writer", AgentLoops::Evolve).await;
    let keeper_token = server.token_for("keeper").await;
    let mut keeper = crate::support::ListenStream::open(&server.addr, &keeper_token, &[]).await;
    let mut agent = crate::support::ListenStream::open(&server.addr, &agent_token, &[]).await;
    wait_for_streams(&server, 2).await;

    write_skill(&server, "open", "open-checks").await;
    let wait = std::time::Duration::from_secs(3);
    assert_eq!(
        keeper.next_within(wait).await.as_deref(),
        Some(LIST_CHANGED)
    );
    assert_eq!(
        agent
            .next_within(std::time::Duration::from_millis(500))
            .await,
        None,
        "the agent outside its run is served the built-ins only"
    );
}

/// **A run's session is told only about what its read limit shows, over
/// HTTP.** The keeper's session marked as an evolve run reads no private
/// domain, so a skill written into lab tells the keeper's plain session
/// (the control) and not the run's; one written into open tells both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_session_is_never_told_about_a_domain_its_limit_hides() {
    let server = RemoteServer::start(Options::TOKENS.with_open_skill()).await;
    let token = server.token_for("keeper").await;
    let mut plain = crate::support::ListenStream::open(&server.addr, &token, &[]).await;
    let mut run = crate::support::ListenStream::open(
        &server.addr,
        &token,
        &[("X-Crystalline-Run-Loop", "evolve")],
    )
    .await;
    wait_for_streams(&server, 2).await;
    let wait = std::time::Duration::from_secs(3);
    let short = std::time::Duration::from_millis(500);

    write_skill(&server, "lab", "lab-checks").await;
    assert_eq!(plain.next_within(wait).await.as_deref(), Some(LIST_CHANGED));
    assert_eq!(
        run.next_within(short).await,
        None,
        "lab is hidden from the run"
    );

    write_skill(&server, "open", "open-checks").await;
    assert_eq!(run.next_within(wait).await.as_deref(), Some(LIST_CHANGED));
    assert_eq!(plain.next_within(wait).await.as_deref(), Some(LIST_CHANGED));
    assert_eq!(run.next_within(short).await, None, "once");
}

/// Whether the `skills/list` answer for `token` (with the run-loop header
/// when given) lists the domain skill `uri`.
async fn lists(server: &RemoteServer, token: &str, run_loop: Option<&str>, uri: &str) -> bool {
    let listed = payload(&mcp(server, "skills/list", json!({}), token, run_loop).await);
    listed["result"]["skills"]
        .as_array()
        .unwrap_or_else(|| panic!("{listed}"))
        .iter()
        .any(|s| s["uri"] == uri)
}

/// The error message of a `resources/directory/read` of `uri`, or `None`
/// when it is answered.
async fn directory_refusal(
    server: &RemoteServer,
    token: &str,
    run_loop: Option<&str>,
    uri: &str,
) -> Option<String> {
    let read = payload(
        &mcp(
            server,
            "resources/directory/read",
            json!({ "uri": uri }),
            token,
            run_loop,
        )
        .await,
    );
    read["error"]["message"].as_str().map(str::to_string)
}

/// **The gates hold for skill engrams as they hold for folder skills.** An
/// agent outside its run is served none: the `skills` tool, `skills/list`,
/// `resources/read` and `resources/directory/read` leave it out or refuse.
/// A run's session is served only the skill engrams its read limit shows:
/// one in open, not one in the private lab. An account that may not read
/// lab is told nothing about lab's skill engram either, with the same
/// refusal as for a skill that does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skill_engrams_pass_the_same_gates_as_folder_skills() {
    let server = RemoteServer::start(Options::TOKENS.with_open_skill()).await;
    write_skill(&server, "open", "open-checks").await;
    write_skill(&server, "lab", "lab-checks").await;
    let open_uri = "skill://domain/open/open-checks/SKILL.md";
    let lab_uri = "skill://domain/lab/lab-checks/SKILL.md";

    // An agent outside its run.
    let agent_token = agent(&server, "writer", AgentLoops::Evolve).await;
    let index = call(&server, &agent_token, "skills", json!({}), None)
        .await
        .unwrap();
    assert!(!index.contains("open-checks"), "{index}");
    assert!(!lists(&server, &agent_token, None, open_uri).await);
    let read = payload(
        &mcp(
            &server,
            "resources/read",
            json!({ "uri": open_uri }),
            &agent_token,
            None,
        )
        .await,
    );
    assert!(
        read["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("reads only during a run"),
        "{read}"
    );
    let refused = directory_refusal(
        &server,
        &agent_token,
        None,
        "skill://domain/open/open-checks",
    )
    .await
    .expect("refused");
    assert!(refused.contains("reads only during a run"), "{refused}");

    // A run's session under its read limit.
    let keeper = server.token_for("keeper").await;
    assert!(lists(&server, &keeper, None, lab_uri).await, "the control");
    assert!(lists(&server, &keeper, Some("evolve"), open_uri).await);
    assert!(
        !lists(&server, &keeper, Some("evolve"), lab_uri).await,
        "lab is hidden from the run"
    );
    assert!(
        directory_refusal(
            &server,
            &keeper,
            Some("evolve"),
            "skill://domain/lab/lab-checks"
        )
        .await
        .is_some()
    );
    let index = call(&server, &keeper, "skills", json!({}), Some("evolve"))
        .await
        .unwrap();
    assert!(
        index.contains("open-checks") && !index.contains("lab-checks"),
        "{index}"
    );

    // An account that may not read lab.
    let out = server.token_for("out").await;
    assert!(lists(&server, &out, None, open_uri).await);
    assert!(!lists(&server, &out, None, lab_uri).await);
    let hidden = directory_refusal(&server, &out, None, "skill://domain/lab/lab-checks")
        .await
        .expect("refused");
    let missing = directory_refusal(&server, &out, None, "skill://domain/lab/no-such")
        .await
        .expect("refused");
    assert_eq!(
        hidden.replace("lab-checks", "X"),
        missing.replace("no-such", "X"),
        "a hidden skill reads as one that does not exist"
    );
    let err = call(
        &server,
        &out,
        "skills",
        json!({ "name": "lab-checks" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("no skill named 'lab-checks'"), "{err}");
}

/// **A run that ends while its session listens takes effect at the next
/// announce.** The session's audience is derived again every time its list
/// is computed: during the run a skill in open tells it; once the lease is
/// given back the next change tells it once more (its list fell back to the
/// built-ins), and after that no skill in open tells it anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_ends_while_listening_falls_back_to_the_built_ins() {
    let server = RemoteServer::start(Options::TOKENS.with_open_skill()).await;
    evolve_work(&server, "open").await;
    let token = agent(&server, "writer", AgentLoops::Evolve).await;
    let lease = take(&server, &token, "evolve").await;
    let mut stream = crate::support::ListenStream::open(
        &server.addr,
        &token,
        &[("X-Crystalline-Run-Loop", "evolve")],
    )
    .await;
    wait_for_streams(&server, 1).await;
    let wait = std::time::Duration::from_secs(3);
    let short = std::time::Duration::from_millis(500);

    write_skill(&server, "open", "during-run").await;
    assert_eq!(
        stream.next_within(wait).await.as_deref(),
        Some(LIST_CHANGED),
        "inside its run it reads open"
    );

    let (_, released) = server
        .ctl(
            Some(&token),
            json!({ "v": 1, "cmd": "automation_lease_release", "loop": "evolve", "domain": "open", "token": lease }),
        )
        .await;
    assert_eq!(released["ok"], true, "{released}");
    write_skill(&server, "open", "after-run").await;
    assert_eq!(
        stream.next_within(wait).await.as_deref(),
        Some(LIST_CHANGED),
        "its list fell back to the built-ins"
    );
    write_skill(&server, "open", "much-later").await;
    assert_eq!(
        stream.next_within(short).await,
        None,
        "outside its run no skill tells it"
    );
}

/// **An agent never reaches `provision`.** It works only during a run, and
/// a run may not call `provision` at all, so every action, a decision or
/// `apply`, is refused by the run gate before the tool's own gates. Those
/// gates answer an agent's decision with the reason it never decides (see
/// `provision_role_refusal`), which is defence in depth behind this one.
#[tokio::test]
async fn an_agent_in_its_run_never_reaches_provision() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let token = agent(&server, "decider", AgentLoops::Evolve).await;
    evolve_work(&server, "open").await;
    let _lease = take(&server, &token, "evolve").await;
    for args in [
        json!({ "action": "allow", "domain": "open" }),
        json!({ "action": "deny", "domain": "open" }),
        json!({ "action": "take", "domain": "open", "artifacts": ["skills/x"] }),
        json!({ "action": "skip", "domain": "open", "artifacts": ["skills/x"] }),
        json!({ "action": "apply" }),
    ] {
        let answer = call(&server, &token, "provision", args.clone(), None).await;
        let refusal = answer.expect_err("a run may not call provision");
        assert!(
            refusal.contains("A run may not call provision"),
            "{args}: {refusal}"
        );
    }
}

/// The sentence the short pointer carries, which names and counts no domain.
const POINTER: &str = "If the Crystalline knowledge routing block is not already in your context";

/// The legacy `initialize` and the modern `server/discover` of one agent
/// session, with the run-loop header when `run_loop` names one: both raw
/// answers.
async fn handshakes(server: &RemoteServer, token: &str, run_loop: Option<&str>) -> [String; 2] {
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(lp) = run_loop {
        headers.push(("X-Crystalline-Run-Loop", lp));
    }
    let initialized = raw_post(
        &server.addr,
        &crate::support::initialize_body_as("agent-gates-test"),
        &headers,
        Some(token),
    )
    .await;
    let discovered = mcp(server, "server/discover", json!({}), token, run_loop).await;
    [initialized, discovered]
}

/// **An agent that may not read gets a handshake that names no domain.**
/// Outside a run of its loop every read is refused, so its onboarding is the
/// short pointer, on `initialize` and on `server/discover` alike. Inside the
/// run it is onboarded to the domains it may read. A session whose loop
/// binding is refused (here a header naming a loop the agent does not run)
/// gets the pointer even while the agent holds a lease.
#[tokio::test]
async fn an_agent_that_may_not_read_gets_a_handshake_that_names_no_domain() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let token = agent(&server, "writer", AgentLoops::Evolve).await;

    for answer in handshakes(&server, &token, None).await {
        assert!(answer.contains(POINTER), "outside a run:\n{answer}");
        assert!(!answer.contains("- open"), "outside a run:\n{answer}");
    }

    work_for_both_loops(&server).await;
    take(&server, &token, "evolve").await;
    for answer in handshakes(&server, &token, None).await {
        assert!(
            answer.contains("- open") && !answer.contains(POINTER),
            "inside the run the domain is named:\n{answer}"
        );
    }
    for answer in handshakes(&server, &token, Some("reflect")).await {
        assert!(answer.contains(POINTER), "refused binding:\n{answer}");
        assert!(!answer.contains("- open"), "refused binding:\n{answer}");
    }
}

// --- engrams in a reflect run (0.41.0) ----------------------------------------

/// A source engram long enough to split.
const SPLITTABLE: &str = "---\ntype: engram\ntitle: Long Note\npermalink: long-note\nstatus: stable\nrecorded_at: 2026-01-01\n---\n\n# Long Note\n\n- [fact] one stays here\n- [fact] two stays here\n- [fact] three stays here\n- [fact] four stays here\n\n## Moves\n\n- [fact] five moves out\n- [fact] six moves out\n";

/// Whether the domain's file `rel` holds `text`.
fn holds(server: &RemoteServer, domain: &str, rel: &str, text: &str) -> bool {
    std::fs::read_to_string(server.file(domain, rel)).is_ok_and(|t| t.contains(text))
}

/// **An agent with both loops changes engrams in its reflect run**, in a
/// session bound to reflect by the header as every runner sends it, and in
/// one without the header: `write_engram`, `edit_engram` and `split_engram`
/// go through and are noted in the reflect lease. A read there does not call
/// the domain read-only. The sweep, a move, a delete and an overwrite stay
/// refused.
#[tokio::test]
async fn an_agent_with_both_loops_changes_engrams_in_its_reflect_run() {
    for run_loop in [Some("reflect"), None] {
        let server = RemoteServer::start(Options::TOKENS).await;
        let nightly = agent(&server, "nightly", AgentLoops::Both).await;
        reflect_work(&server, "open").await;
        std::fs::write(server.file("open", "long-note.md"), SPLITTABLE).unwrap();
        server.engine.sync(None).await.unwrap();
        take(&server, &nightly, "reflect").await;

        let read = call(
            &server,
            &nightly,
            "read_engram",
            json!({ "domain": "open", "identifier": "open-note" }),
            run_loop,
        )
        .await
        .unwrap();
        assert!(!read.contains("read_only"), "{read}");
        for (tool, args) in [
            (
                "write_engram",
                json!({ "domain": "open", "title": "From A Person", "content": "- [fact] corrected" }),
            ),
            (
                "edit_engram",
                json!({ "domain": "open", "identifier": "open-note", "operation": "append", "content": "- [fact] and once more" }),
            ),
            (
                "split_engram",
                json!({ "domain": "open", "identifier": "long-note", "title": "Moved Part", "sections": ["## Moves"] }),
            ),
        ] {
            let done = call(&server, &nightly, tool, args, run_loop).await;
            assert!(done.is_ok(), "{run_loop:?} {tool}: {done:?}");
        }
        assert_eq!(
            noted(&server, "reflect").await,
            [
                "from-a-person.md",
                "long-note.md",
                "moved-part.md",
                "open-note.md"
            ],
            "{run_loop:?}"
        );

        for (tool, args, why) in [
            (
                "evolve_engrams",
                json!({ "domains": ["open"] }),
                "evolve_engrams is evolve work",
            ),
            (
                "move_engram",
                json!({ "domain": "open", "identifier": "open-note", "destination": "notes/open-note.md" }),
                "A run may not call move_engram",
            ),
            (
                "delete_engram",
                json!({ "domain": "open", "identifier": "open-note" }),
                "A run may not call delete_engram",
            ),
            (
                "write_engram",
                json!({ "domain": "open", "title": "From A Person", "content": "- [fact] no", "overwrite": true }),
                "overwrite: true",
            ),
        ] {
            let refused = call(&server, &nightly, tool, args, run_loop)
                .await
                .unwrap_err();
            assert!(refused.contains(why), "{run_loop:?} {tool}: {refused}");
        }
        assert!(holds(&server, "open", "from-a-person.md", "corrected"));
        assert!(server.file("open", "open-note.md").exists());
    }
}

/// **Only an agent's own question over the ctl route is a sign of its
/// runner**: the same question with a person's token is not.
#[tokio::test]
async fn an_agents_status_question_over_ctl_moves_last_seen() {
    use crystalline_core::metrics;
    let recording = metrics::testing::record_all(metrics::Options { domains: false });
    let server = RemoteServer::start(Options::TOKENS).await;
    let nightly = agent(&server, "nightly", AgentLoops::Reflect).await;
    let person = server.token_for("keeper").await;
    let added = std::time::Instant::now();
    let ask = async |token: &str| {
        let body = json!({ "v": 1, "cmd": "automation_status", "loop": "reflect" });
        let (code, reply) = server.ctl(Some(token), body).await;
        assert_eq!((code, &reply["ok"]), (200, &json!(true)), "{reply}");
    };
    let age = || {
        let [point] = &recording.points("crystalline.loop.runner.last_seen")[..] else {
            panic!("one loop has an agent");
        };
        assert_eq!(point.tags, [("loop", "reflect".to_string())]);
        point.value
    };
    ask(&person).await;
    let since = added.elapsed().as_secs_f64();
    assert!(age() >= since);
    let asked = std::time::Instant::now();
    ask(&nightly).await;
    assert!(age() <= asked.elapsed().as_secs_f64());
}

/// **An agent set up for reflect only changes no engram**, and the refusal
/// says that it is not set up for evolve. The loops are read again on every
/// call: an agent changed from both loops to reflect loses the right with
/// its next call, inside the same run, and one changed to evolve is out of
/// its reflect run.
#[tokio::test]
async fn an_agent_with_only_the_reflect_loop_changes_no_engram() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    reflect_work(&server, "open").await;
    take(&server, &nightly, "reflect").await;
    let write = |title: &str| json!({ "domain": "open", "title": title, "content": "- [fact] x" });
    call(
        &server,
        &nightly,
        "write_engram",
        write("While Both"),
        Some("reflect"),
    )
    .await
    .unwrap();

    server
        .auth
        .set_agent_loops("nightly", AgentLoops::Reflect)
        .await
        .unwrap();
    for run_loop in [Some("reflect"), None] {
        for (tool, args) in [
            ("write_engram", write("No More")),
            (
                "edit_engram",
                json!({ "domain": "open", "identifier": "open-note", "operation": "append", "content": "- [fact] no" }),
            ),
            (
                "split_engram",
                json!({ "domain": "open", "identifier": "open-note", "title": "Part", "observations": [1] }),
            ),
        ] {
            let refused = call(&server, &nightly, tool, args, run_loop)
                .await
                .unwrap_err();
            assert!(
                refused.contains("This agent is not set up for the evolve loop")
                    && refused.contains(tool),
                "{tool}: {refused}"
            );
        }
    }
    assert!(!server.file("open", "no-more.md").exists());
    assert_eq!(noted(&server, "reflect").await, ["while-both.md"]);

    server
        .auth
        .set_agent_loops("nightly", AgentLoops::Evolve)
        .await
        .unwrap();
    for run_loop in [Some("reflect"), None] {
        let refused = call(
            &server,
            &nightly,
            "write_engram",
            write("No More"),
            run_loop,
        )
        .await;
        assert!(refused.is_err(), "{refused:?}");
    }
    assert!(!server.file("open", "no-more.md").exists());
}

/// **A session bound to evolve gets nothing from a reflect lease**: an
/// engram write is refused, and the reflect lease notes nothing.
#[tokio::test]
async fn a_session_bound_to_evolve_changes_no_engram_with_a_reflect_lease() {
    let server = RemoteServer::start_with(Options::TOKENS, &["beta"]).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    evolve_work(&server, "beta").await;
    reflect_work(&server, "open").await;
    take(&server, &nightly, "reflect").await;
    let args = json!({ "domain": "open", "title": "Evolve Fix", "content": "- [fact] no" });
    let refused = call(
        &server,
        &nightly,
        "write_engram",
        args.clone(),
        Some("evolve"),
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("An agent works only during a run"),
        "{refused}"
    );
    // With an evolve lease elsewhere the session is inside a run, and open is
    // still not its domain.
    take_on(&server, &nightly, "evolve", "beta").await;
    let refused = call(&server, &nightly, "write_engram", args, Some("evolve"))
        .await
        .unwrap_err();
    assert!(
        refused.contains("no live evolve lease on 'open'"),
        "{refused}"
    );
    assert!(!server.file("open", "evolve-fix.md").exists());
    assert!(noted(&server, "reflect").await.is_empty());
}

/// **A reflect run changes engrams on the domain of its lease only.** On
/// another domain the write is refused, without a lease there and with the
/// agent's evolve lease there. The read limit is the reflect run's as before:
/// it reads the other shared domain, and not the private one.
#[tokio::test]
async fn a_reflect_run_changes_engrams_on_its_own_domain_only() {
    let server = RemoteServer::start_with(Options::TOKENS, &["beta"]).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    reflect_work(&server, "open").await;
    evolve_work(&server, "beta").await;
    take(&server, &nightly, "reflect").await;
    let write = json!({ "domain": "beta", "title": "Beta Fix", "content": "- [fact] no" });
    let refused = call(
        &server,
        &nightly,
        "write_engram",
        write.clone(),
        Some("reflect"),
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("no live reflect lease on 'beta'"),
        "{refused}"
    );
    take_on(&server, &nightly, "evolve", "beta").await;
    let refused = call(&server, &nightly, "write_engram", write, Some("reflect"))
        .await
        .unwrap_err();
    assert!(
        refused.contains("no live reflect lease on 'beta'"),
        "{refused}"
    );
    assert!(!server.file("beta", "beta-fix.md").exists());
    let refused = call(
        &server,
        &nightly,
        "write_engram",
        json!({ "title": "Nowhere", "content": "- [fact] no" }),
        Some("reflect"),
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("An agent names the domain of its run"),
        "{refused}"
    );
    for (domain, readable) in [("beta", true), ("lab", false)] {
        let read = call(
            &server,
            &nightly,
            "read_engram",
            json!({ "domain": domain, "identifier": format!("{domain}-note") }),
            Some("reflect"),
        )
        .await;
        assert_eq!(read.is_ok(), readable, "{domain}: {read:?}");
    }
}

/// **The prompt names the capture skill only to an agent that may change
/// engrams**: with both loops, and to an account as before. An agent with the
/// reflect loop only gets the prompt without that rule.
#[tokio::test]
async fn only_an_agent_with_both_loops_is_told_to_read_the_capture_skill() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    let curator = agent(&server, "curator", AgentLoops::Reflect).await;
    let boss = server.token_for("boss").await;
    reflect_work(&server, "open").await;
    for (token, told) in [(&nightly, true), (&curator, false), (&boss, true)] {
        let (_, reply) = server
            .ctl(
                Some(token),
                json!({ "v": 1, "cmd": "automation_prompt", "loop": "reflect", "domain": "open" }),
            )
            .await;
        assert_eq!(reply["ok"], true, "{reply}");
        let prompt = reply["data"]["prompt"].as_str().unwrap();
        assert_eq!(prompt.contains("`crystalline-capture`"), told, "{prompt}");
        assert_eq!(prompt.contains("Take it into the engrams"), told);
        assert_eq!(prompt.contains("This agent may not change engrams"), !told);
        assert!(!prompt.contains("{capture_rule}"), "{prompt}");
    }
}

/// The reflect queue as the agent's run reads it: `(kind, what)` of every item.
async fn queue(server: &RemoteServer, token: &str, domain: &str) -> Vec<(String, String)> {
    let answer = call(
        server,
        token,
        "reflect",
        json!({ "domains": [domain], "stale": true }),
        Some("reflect"),
    )
    .await
    .unwrap();
    let answer: Value = serde_json::from_str(&answer).unwrap_or_else(|e| panic!("{e}: {answer}"));
    answer["queue"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["kind"].as_str().unwrap().to_string(),
                i["what"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// A person changes the section of `d.md` on `domain`.
async fn person_corrects(server: &RemoteServer, domain: &str) {
    let rel = "reflections/d.md";
    let text = std::fs::read_to_string(server.file(domain, rel)).unwrap();
    server
        .engine
        .write_reflection(
            &WriteReflectionParams {
                domain: domain.into(),
                path: "d.md".into(),
                markdown: Some(format!("{text}\n\nThey run at noon now.\n")),
                ..Default::default()
            },
            &ReflectionCaller::person(Scope::Unrestricted, "keeper"),
        )
        .await
        .unwrap();
}

/// **What a reflect run writes into engrams does not come back to it.** The
/// agent takes a person's correction into an engram it changes and into a new
/// one, and writes the section with both as its sources: the next queue holds
/// no feedback and no update for them. Written the other way round (the
/// section first, then the engram) the section comes back once, as changed,
/// and is gone when the section is written again.
#[tokio::test]
async fn a_reflect_runs_engram_writes_never_come_back_to_the_next_run() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    reflect_work(&server, "open").await;
    person_corrects(&server, "open").await;
    take(&server, &nightly, "reflect").await;
    let before = queue(&server, &nightly, "open").await;
    assert!(
        before.contains(&("feedback".to_string(), "changed".to_string())),
        "{before:?}"
    );
    let reflect = Some("reflect");
    let edit = |text: &str| json!({ "domain": "open", "identifier": "open-note", "operation": "append", "content": text });
    let section = json!({
        "domain": "open", "path": "d.md", "operation": "replace_section",
        "section": "## Night deploys", "content": "Deploys run at noon.",
        "sources": { "aaaa1111": ["open-note", "deploy-time"] },
    });
    call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "open", "title": "Deploy Time", "content": "- [fact] deploys run at noon" }),
        reflect,
    )
    .await
    .unwrap();
    call(
        &server,
        &nightly,
        "edit_engram",
        edit("- [fact] at noon"),
        reflect,
    )
    .await
    .unwrap();
    call(
        &server,
        &nightly,
        "write_reflection",
        section.clone(),
        reflect,
    )
    .await
    .unwrap();
    let ours = |q: Vec<(String, String)>| -> Vec<(String, String)> {
        q.into_iter().filter(|(kind, _)| kind != "review").collect()
    };
    assert_eq!(ours(queue(&server, &nightly, "open").await), []);

    // The engram changed after its section: one update, and none after the
    // section is written again.
    call(
        &server,
        &nightly,
        "edit_engram",
        edit("- [fact] every day"),
        reflect,
    )
    .await
    .unwrap();
    assert_eq!(
        ours(queue(&server, &nightly, "open").await),
        [("update".to_string(), "source_changed".to_string())]
    );
    call(&server, &nightly, "write_reflection", section, reflect)
        .await
        .unwrap();
    assert_eq!(ours(queue(&server, &nightly, "open").await), []);
}

// --- what a reflect run shares ------------------------------------------------

/// A server whose team domain `common` shares directly and keeps its
/// Reflection here, with work for both loops, and the agent `nightly` with both
/// loops and its token.
async fn direct_common() -> (RemoteServer, String) {
    let server = RemoteServer::start(Options::TOKENS.with_forge().with_public_url()).await;
    let forge = server.forge.clone().unwrap();
    let manifest = crate::fixture::COMMON_MANIFEST.replace(
        "status: current\n",
        &format!(
            "status: current\nsharing: direct\nreflection: on\nreflection_home: http://{}\n",
            server.addr
        ),
    );
    let head = forge.branch_commit("main").unwrap();
    let mut tree = std::collections::BTreeMap::from([
        ("MANIFEST.md".to_string(), manifest.into_bytes()),
        (
            "team-note.md".to_string(),
            engram("Team Note", "team-note", "the team vent is grey").into_bytes(),
        ),
    ]);
    for (rel, text) in summary_pair() {
        tree.insert(rel.to_string(), text.into_bytes());
    }
    let commit = forge.add_commit_on(tree, Some(&head));
    forge.set_branch("main", &commit);
    server
        .engine
        .origin_update(Some("common"), &Scope::Unrestricted)
        .await
        .unwrap();
    page_and_thread(&server, "common").await;
    let token = agent(&server, "nightly", AgentLoops::Both).await;
    (server, token)
}

/// One verb of a held lease on `common`, as the runner sends it: its data.
async fn held(server: &RemoteServer, token: &str, cmd: &str, lp: &str, rest: Value) -> Value {
    let mut body = json!({ "v": 1, "cmd": cmd, "loop": lp, "domain": "common" });
    for (key, value) in rest.as_object().unwrap() {
        body[key] = value.clone();
    }
    let (_, reply) = server.ctl(Some(token), body).await;
    assert_eq!(reply["ok"], true, "{cmd}: {reply}");
    reply["data"].clone()
}

async fn share(server: &RemoteServer, token: &str, lp: &str, lease: &str) -> Value {
    held(
        server,
        token,
        "automation_share",
        lp,
        json!({ "token": lease, "summary": "The run." }),
    )
    .await
}

async fn record_done(server: &RemoteServer, token: &str, lp: &str, lease: &str) -> Value {
    let report = json!({ "started_at": "", "outcome": "done", "done": 1, "summary": "The run." });
    held(
        server,
        token,
        "automation_run_record",
        lp,
        json!({ "token": lease, "report": report }),
    )
    .await
}

/// The files a share answer names, sorted.
fn files(shared: &Value) -> Vec<String> {
    let mut files: Vec<String> = shared["files"]
        .as_array()
        .unwrap_or_else(|| panic!("{shared}"))
        .iter()
        .map(|f| f.as_str().unwrap().to_string())
        .collect();
    files.sort();
    files
}

/// An engram write on `common` in a session of `lp`.
async fn writes(server: &RemoteServer, token: &str, lp: &str, title: &str) {
    call(
        server,
        token,
        "write_engram",
        json!({ "domain": "common", "title": title, "content": format!("- [fact] {title}") }),
        Some(lp),
    )
    .await
    .unwrap();
}

/// An append to `team-note` on `common` in a session of `lp`.
async fn edits_team_note(server: &RemoteServer, token: &str, lp: &str, text: &str) {
    call(
        server,
        token,
        "edit_engram",
        json!({ "domain": "common", "identifier": "team-note", "operation": "append", "content": format!("- [fact] {text}") }),
        Some(lp),
    )
    .await
    .unwrap();
}

/// How many calls to the forge start with `prefix`.
fn calls(server: &RemoteServer, prefix: &str) -> usize {
    let calls = server.forge.as_ref().unwrap().calls();
    calls.iter().filter(|c| c.starts_with(prefix)).count()
}

/// **At its end a reflect run's engram changes go out as a pull request**,
/// also on a domain that shares directly: one opens, main gets no commit, and
/// no Reflection page is in it, though the run wrote one. The run is recorded
/// as done with its address. A second run adds to the open pull request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reflect_run_of_an_agent_shares_its_engrams_as_a_pull_request() {
    let (server, nightly) = direct_common().await;
    let forge = server.forge.clone().unwrap();
    let main = forge.branch_commit("main").unwrap();
    let lease = take_on(&server, &nightly, "reflect", "common").await;
    writes(&server, &nightly, "reflect", "From A Person").await;
    call(
        &server,
        &nightly,
        "write_reflection",
        json!({ "domain": "common", "path": "d.md", "operation": "replace_section", "section": "## Night deploys", "content": "New words.", "sources": { "aaaa1111": ["from-a-person"] } }),
        Some("reflect"),
    )
    .await
    .unwrap();
    call(
        &server,
        &nightly,
        "write_reflection",
        json!({ "domain": "common", "action": "write_asset", "path": "assets/flow.svg", "content": "<svg xmlns=\"http://www.w3.org/2000/svg\"/>" }),
        Some("reflect"),
    )
    .await
    .unwrap();
    edits_team_note(&server, &nightly, "reflect", "a first time").await;
    let one = share(&server, &nightly, "reflect", &lease).await;
    assert_eq!(one["outcome"], "shared", "{one}");
    assert_eq!(one["attributed"], true, "{one}");
    assert_eq!(files(&one), ["from-a-person.md", "team-note.md"], "{one}");
    assert_eq!(calls(&server, "create_proposal"), 1);
    assert_eq!(forge.branch_commit("main").unwrap(), main);
    let recorded = record_done(&server, &nightly, "reflect", &lease).await;
    assert_eq!(recorded["run"]["outcome"], "done", "{recorded}");
    assert_eq!(recorded["run"]["pr_url"], one["url"], "{recorded}");

    // The thread is left for a person at its version, so the second run has
    // a person's change to work.
    person_corrects(&server, "common").await;
    let lease = take_on(&server, &nightly, "reflect", "common").await;
    writes(&server, &nightly, "reflect", "Once More").await;
    edits_team_note(&server, &nightly, "reflect", "a second time").await;
    let two = share(&server, &nightly, "reflect", &lease).await;
    assert_eq!(two["outcome"], "shared", "{two}");
    assert_eq!(two["url"], one["url"], "the same pull request");
    assert_eq!(two["held_back"], json!([]), "{two}");
    for file in ["once-more.md", "team-note.md"] {
        assert!(files(&two).contains(&file.to_string()), "{file}: {two}");
    }
    assert!(
        !files(&two).iter().any(|f| f.starts_with("reflections/")),
        "{two}"
    );
    assert_eq!(calls(&server, "create_proposal"), 1);
    assert_eq!(forge.branch_commit("main").unwrap(), main);
}

/// **A domain without an origin shares nothing, and the run still ends
/// done.** The engram stays changed on the domain.
#[tokio::test]
async fn a_reflect_run_without_an_origin_shares_nothing_and_ends_done() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let nightly = agent(&server, "nightly", AgentLoops::Both).await;
    reflect_work(&server, "open").await;
    let lease = take(&server, &nightly, "reflect").await;
    call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "open", "title": "From A Person", "content": "- [fact] corrected" }),
        Some("reflect"),
    )
    .await
    .unwrap();
    for (cmd, rest, key, value) in [
        (
            "automation_share",
            json!({ "summary": "The run." }),
            "/outcome",
            "no_origin",
        ),
        (
            "automation_run_record",
            json!({ "report": { "started_at": "", "outcome": "done", "done": 1, "summary": "ok" } }),
            "/run/outcome",
            "done",
        ),
    ] {
        let mut body =
            json!({ "v": 1, "cmd": cmd, "loop": "reflect", "domain": "open", "token": lease });
        for (k, v) in rest.as_object().unwrap() {
            body[k] = v.clone();
        }
        let (_, reply) = server.ctl(Some(&nightly), body).await;
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["data"].pointer(key).unwrap(), value, "{reply}");
    }
    assert!(holds(&server, "open", "from-a-person.md", "corrected"));
}

/// **A reflect and an evolve run of one agent on one domain at the same time
/// each share their own engrams**: neither carries the other's, and none is
/// lost. An engram both changed is shared by the run that ends first, and
/// what the other one adds after that is shared by the other one, not held
/// back as a person's work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reflect_and_an_evolve_run_at_once_each_share_their_own_engrams() {
    let (server, nightly) = direct_common().await;
    let evolve = take_on(&server, &nightly, "evolve", "common").await;
    writes(&server, &nightly, "evolve", "Evolve Fix").await;
    edits_team_note(&server, &nightly, "evolve", "from evolve").await;
    // The reflect run starts while evolve's changes wait to be shared.
    let reflect = take_on(&server, &nightly, "reflect", "common").await;
    writes(&server, &nightly, "reflect", "Reflect Fix").await;

    let one = share(&server, &nightly, "evolve", &evolve).await;
    assert_eq!(one["outcome"], "shared", "{one}");
    let shared = files(&one);
    for (file, there) in [
        ("evolve-fix.md", true),
        ("team-note.md", true),
        ("reflect-fix.md", false),
    ] {
        assert_eq!(shared.contains(&file.to_string()), there, "{file}: {one}");
    }
    edits_team_note(&server, &nightly, "reflect", "from reflect").await;
    let two = share(&server, &nightly, "reflect", &reflect).await;
    assert_eq!(two["outcome"], "shared", "{two}");
    assert_eq!(two["held_back"], json!([]), "{two}");
    let shared = files(&two);
    for file in ["reflect-fix.md", "team-note.md"] {
        assert!(shared.contains(&file.to_string()), "{file}: {two}");
    }
}

/// A person changes `team-note.md` on `common` in the folder and shares
/// nothing.
async fn person_edits_team_note(server: &RemoteServer) {
    let file = server.file("common", "team-note.md");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{text}- [fact] a person's own words\n")).unwrap();
    server.engine.sync(Some("common")).await.unwrap();
}

/// The reflect run of `token` writes a new engram and changes `team-note`,
/// then shares: the new engram goes out and `team-note.md` is held back.
async fn reflect_holds_back_team_note(server: &RemoteServer, token: &str, new: &str) {
    let sent = || {
        let files = server.forge.as_ref().unwrap().sent_files();
        files.iter().filter(|f| *f == "team-note.md").count()
    };
    let before = sent();
    let lease = take_on(server, token, "reflect", "common").await;
    writes(server, token, "reflect", new).await;
    edits_team_note(server, token, "reflect", "from reflect").await;
    let shared = share(server, token, "reflect", &lease).await;
    assert_eq!(shared["outcome"], "shared", "{shared}");
    assert_eq!(shared["held_back"], json!(["team-note.md"]), "{shared}");
    let file = format!("{}.md", new.to_lowercase().replace(' ', "-"));
    assert!(files(&shared).contains(&file), "{file}: {shared}");
    assert_eq!(sent(), before, "the text of the file never leaves");
}

/// **An account's two runs at once are told apart from a person as an
/// agent's are**: what its evolve run wrote and nobody touched since is
/// shared by its reflect run when that run changes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accounts_reflect_run_shares_what_its_evolve_run_wrote_before_it() {
    let (server, _) = direct_common().await;
    let boss = server.token_for("boss").await;
    take_on(&server, &boss, "evolve", "common").await;
    edits_team_note(&server, &boss, "evolve", "from evolve").await;
    let reflect = take_on(&server, &boss, "reflect", "common").await;
    edits_team_note(&server, &boss, "reflect", "from reflect").await;
    let shared = share(&server, &boss, "reflect", &reflect).await;
    assert_eq!(shared["outcome"], "shared", "{shared}");
    assert_eq!(shared["held_back"], json!([]), "{shared}");
    assert_eq!(files(&shared), ["team-note.md"], "{shared}");
}

/// **A person's edit on top of the other run's write is the person's**: the
/// evolve run writes the engram, a person changes it and shares nothing, and
/// the reflect run that starts then holds it back though it changes it too.
/// The same for an agent and for an account.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_persons_edit_after_the_other_runs_write_is_held_back() {
    for account in [false, true] {
        let (server, nightly) = direct_common().await;
        let token = if account {
            server.token_for("boss").await
        } else {
            nightly
        };
        take_on(&server, &token, "evolve", "common").await;
        edits_team_note(&server, &token, "evolve", "from evolve").await;
        person_edits_team_note(&server).await;
        reflect_holds_back_team_note(&server, &token, "Reflect Fix").await;
    }
}

/// **A stale lease vouches for nothing**: the evolve run wrote the engram and
/// stopped renewing. Nobody touched the file since, and a reflect run started
/// later holds it back, for an agent and for an account.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_run_with_a_stale_lease_wrote_is_held_back() {
    use crystalline_core::automation::LEASE_STALE_SECS;
    use crystalline_core::time;
    for account in [false, true] {
        let (server, nightly) = direct_common().await;
        let token = if account {
            server.token_for("boss").await
        } else {
            nightly
        };
        let now = time::parse_rfc3339(&time::now().rfc3339()).unwrap();
        server.engine.set_automation_now(Some(now));
        take_on(&server, &token, "evolve", "common").await;
        edits_team_note(&server, &token, "evolve", "from evolve").await;
        server
            .engine
            .set_automation_now(Some(now + time::seconds(LEASE_STALE_SECS + 60)));
        reflect_holds_back_team_note(&server, &token, "Reflect Fix").await;
    }
}

/// One finished reflect run that shared `team-note.md` in the pull request 1,
/// and work for the next one.
async fn one_shared_run(server: &RemoteServer, token: &str) {
    let lease = take_on(server, token, "reflect", "common").await;
    edits_team_note(server, token, "reflect", "a first time").await;
    let one = share(server, token, "reflect", &lease).await;
    assert_eq!(files(&one), ["team-note.md"], "{one}");
    record_done(server, token, "reflect", &lease).await;
    person_corrects(server, "common").await;
}

/// **A person's edit after the first share is held back**, though the pull
/// request that carries the file is still open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_persons_edit_of_a_file_an_open_pull_request_carries_is_held_back() {
    let (server, nightly) = direct_common().await;
    one_shared_run(&server, &nightly).await;
    person_edits_team_note(&server).await;
    reflect_holds_back_team_note(&server, &nightly, "Once More").await;
}

/// **A pull request closed without a merge vouches for nothing**: the team
/// declined the change, so the file is a person's to decide.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_of_a_declined_pull_request_is_held_back() {
    let (server, nightly) = direct_common().await;
    one_shared_run(&server, &nightly).await;
    server
        .forge
        .as_ref()
        .unwrap()
        .set_proposal_state(1, crystalline_remote::provider::ProposalState::Declined);
    server
        .engine
        .origin_update(Some("common"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(holds(&server, "common", "team-note.md", "a first time"));
    reflect_holds_back_team_note(&server, &nightly, "Once More").await;
}

/// **The evolve home's line belongs to the evolve run**: an evolve take that
/// claims the home while a reflect run of the same agent goes on notes the
/// MANIFEST in the evolve lease only, so the reflect run's pull request does
/// not carry it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reflect_run_does_not_carry_the_evolve_homes_claim() {
    let (server, nightly) = direct_common().await;
    let reflect = take_on(&server, &nightly, "reflect", "common").await;
    writes(&server, &nightly, "reflect", "Reflect Fix").await;
    let evolve = take_on(&server, &nightly, "evolve", "common").await;
    assert!(holds(&server, "common", "MANIFEST.md", "evolve_home: "));
    let one = share(&server, &nightly, "reflect", &reflect).await;
    assert_eq!(files(&one), ["reflect-fix.md"], "{one}");
    assert_eq!(one["held_back"], json!([]), "{one}");
    let two = share(&server, &nightly, "evolve", &evolve).await;
    assert!(files(&two).contains(&"MANIFEST.md".to_string()), "{two}");
}

/// **On a domain in review mode a reflect run writes the agent's own draft**
/// and shares it the same way: the domain's folder does not change, the pull
/// request carries the engram, and a draft evolve writes at the same time
/// stays out of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_a_reviewing_domain_a_reflect_run_shares_the_agents_draft() {
    let (server, nightly) = direct_common().await;
    server
        .engine
        .set_review_mode(
            "common",
            Some(crystalline_core::config::ReviewMode::Overlay),
            crystalline_service::ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let evolve = take_on(&server, &nightly, "evolve", "common").await;
    let reflect = take_on(&server, &nightly, "reflect", "common").await;
    writes(&server, &nightly, "evolve", "Evolve Fix").await;
    writes(&server, &nightly, "reflect", "Reflect Fix").await;
    edits_team_note(&server, &nightly, "reflect", "from reflect").await;
    assert!(!server.file("common", "reflect-fix.md").exists());
    assert!(!holds(&server, "common", "team-note.md", "from reflect"));

    let one = share(&server, &nightly, "reflect", &reflect).await;
    assert_eq!(one["outcome"], "shared", "{one}");
    assert_eq!(files(&one), ["reflect-fix.md", "team-note.md"], "{one}");
    let two = share(&server, &nightly, "evolve", &evolve).await;
    assert_eq!(two["outcome"], "shared", "{two}");
    assert!(files(&two).contains(&"evolve-fix.md".to_string()), "{two}");

    // The next reflect run changes the engram again while the pull request
    // is open: the draft is still the agent's, so the change goes out too.
    record_done(&server, &nightly, "reflect", &reflect).await;
    person_corrects(&server, "common").await;
    let reflect = take_on(&server, &nightly, "reflect", "common").await;
    edits_team_note(&server, &nightly, "reflect", "once more").await;
    let three = share(&server, &nightly, "reflect", &reflect).await;
    assert_eq!(three["outcome"], "shared", "{three}");
    assert_eq!(three["held_back"], json!([]), "{three}");
    assert!(
        files(&three).contains(&"team-note.md".to_string()),
        "{three}"
    );
}

/// **A reflect run's draft engrams give no endless update either** on a
/// domain in review mode, where a page is held against the team's copy: a
/// section keeps its source while the changed engram waits for its merge, a
/// new engram can be no source before that, and after the merge the changed
/// one comes back once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_a_reviewing_domain_a_draft_engram_makes_no_endless_update() {
    let (server, nightly) = direct_common().await;
    server
        .engine
        .set_review_mode(
            "common",
            Some(crystalline_core::config::ReviewMode::Overlay),
            crystalline_service::ReviewModeConfirm::Confirmed { folds: Vec::new() },
            &Scope::Unrestricted,
        )
        .await
        .unwrap();
    let lease = take_on(&server, &nightly, "reflect", "common").await;
    writes(&server, &nightly, "reflect", "Reflect Fix").await;
    edits_team_note(&server, &nightly, "reflect", "from reflect").await;
    let section = |source: &str| json!({ "domain": "common", "path": "d.md", "operation": "replace_section", "section": "## Night deploys", "content": "New words.", "sources": { "aaaa1111": [source] } });
    let refused = call(
        &server,
        &nightly,
        "write_reflection",
        section("reflect-fix"),
        Some("reflect"),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("no engram 'reflect-fix'"), "{refused}");
    call(
        &server,
        &nightly,
        "write_reflection",
        section("team-note"),
        Some("reflect"),
    )
    .await
    .unwrap();
    let of_sources = |queue: Vec<(String, String)>| -> Vec<String> {
        queue
            .into_iter()
            .filter(|(kind, what)| kind == "feedback" || what.starts_with("source_"))
            .map(|(_, what)| what)
            .collect()
    };
    assert!(of_sources(queue(&server, &nightly, "common").await).is_empty());

    // Merged and pulled.
    let shared = share(&server, &nightly, "reflect", &lease).await;
    let branch = shared["url"]
        .as_str()
        .and_then(|url| url.strip_prefix("https://github.test/"))
        .and_then(|rest| rest.strip_suffix("/pull/1"))
        .unwrap_or_else(|| panic!("{shared}"));
    let forge = server.forge.clone().unwrap();
    forge.set_branch("main", &forge.branch_commit(branch).unwrap());
    forge.set_proposal_state(1, crystalline_remote::provider::ProposalState::Merged);
    server
        .engine
        .origin_update(Some("common"), &Scope::Unrestricted)
        .await
        .unwrap();
    assert!(holds(&server, "common", "team-note.md", "from reflect"));
    assert_eq!(
        of_sources(queue(&server, &nightly, "common").await),
        ["source_changed"]
    );
    call(
        &server,
        &nightly,
        "write_reflection",
        section("team-note"),
        Some("reflect"),
    )
    .await
    .unwrap();
    assert!(of_sources(queue(&server, &nightly, "common").await).is_empty());
}

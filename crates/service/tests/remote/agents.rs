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

/// Give `domain` a mechanical evolve finding (V103), so evolve is due there.
async fn evolve_work(server: &RemoteServer, domain: &str) {
    std::fs::write(
        server.file(domain, "summary-doc.md"),
        engram(
            "Summary doc",
            "summary-doc",
            "The distilled version of the migration write-up.\n\n- summarizes [[Full text doc]]\n- [context] written after the migration closed",
        ),
    )
    .unwrap();
    std::fs::write(
        server.file(domain, "full-text-doc.md"),
        engram(
            "Full text doc",
            "full-text-doc",
            "The full migration write-up with the shard tables.\n\n- [context] the source the summary was cut from\n- [lesson] keep the tables out of the summary",
        ),
    )
    .unwrap();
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
/// header the session has that loop's rights only and notes into that lease
/// only. A header naming no loop, or a loop the agent does not run, is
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

    // Bound to reflect: the reflect rights only, so no engram write.
    let refused = call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "open", "title": "Reflect Fix", "content": "- [fact] no" }),
        Some("reflect"),
    )
    .await;
    assert!(refused.is_err(), "{refused:?}");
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
        ["reflections/assets/flow.svg"]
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
/// (b) an engram write while it holds only the reflect lease;
/// (c) an engram write on B while it holds evolve on A and reflect on B.
/// Nothing is written, and the lease it holds notes nothing.
#[tokio::test]
async fn a_loops_work_needs_that_loops_lease_on_that_domain() {
    let server = RemoteServer::start_with(Options::TOKENS, &["beta"]).await;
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

    // (b) only the reflect lease on open: evolve's work skips no rule.
    take_on(&server, &nightly, "reflect", "open").await;
    let refused = call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "open", "title": "Reflect Fix", "content": "- [fact] no" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("write_engram is evolve work")
            && refused.contains("no live evolve lease on 'open'"),
        "{refused}"
    );
    assert!(!server.file("open", "reflect-fix.md").exists());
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

    // (c) evolve on beta's neighbour and reflect on beta: no engram write on
    // beta. Beta has no evolve work, so evolve is taken on open.
    evolve_work(&server, "open").await;
    take_on(&server, &nightly, "evolve", "open").await;
    take_on(&server, &nightly, "reflect", "beta").await;
    let refused = call(
        &server,
        &nightly,
        "write_engram",
        json!({ "domain": "beta", "title": "Beta Fix", "content": "- [fact] no" }),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("no live evolve lease on 'beta'"),
        "{refused}"
    );
    assert!(!server.file("beta", "beta-fix.md").exists());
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

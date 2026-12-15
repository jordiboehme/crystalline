//! The remote `engram_facts` tool: the checksum, title, status and mtime of
//! the engrams a connected machine's reflection cites or covers, and the
//! client half that asks every connected server for them at once.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::fixture::{Options, Play, RemoteServer};
use crate::local::LocalMachine;

fn tool(name: &str, args: Value) -> Value {
    json!({ "v": 1, "cmd": "tool", "tool": name, "args": args })
}

async fn write(server: &RemoteServer, token: &str, domain: &str, title: &str, folder: &str) {
    let (_, reply) = server
        .ctl(
            Some(token),
            tool(
                "write_engram",
                json!({ "domain": domain, "title": title, "folder": folder, "content": "- [fact] kept" }),
            ),
        )
        .await;
    assert_eq!(reply["ok"], true, "{reply}");
}

#[tokio::test]
async fn engram_facts_answers_cited_permalinks_with_checksums() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let keeper = server.token_for("keeper").await;
    write(&server, &keeper, "open", "Fact One", "").await;
    write(&server, &keeper, "open", "Fact Two", "").await;
    let (_, read) = server
        .ctl(
            Some(&keeper),
            tool(
                "read_engram",
                json!({ "domain": "open", "identifier": "fact-one" }),
            ),
        )
        .await;
    let checksum = read["data"]["checksum"].as_str().unwrap().to_string();

    let (_, reply) = server
        .ctl(
            Some(&keeper),
            tool(
                "engram_facts",
                json!({ "domain": "open", "permalinks": ["fact-one"] }),
            ),
        )
        .await;
    assert_eq!(reply["ok"], true, "{reply}");
    let data = &reply["data"];
    assert_eq!(data["domain"], "open");
    assert_eq!(data["truncated"], false);
    let facts = data["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 1, "{reply}");
    assert_eq!(facts[0]["permalink"], "fact-one");
    assert_eq!(facts[0]["title"], "Fact One");
    assert_eq!(facts[0]["checksum"], checksum.as_str());
    assert!(facts[0]["status"].is_string());
    assert!(facts[0]["mtime"].is_i64());
    assert!(
        data["web_url_template"]
            .as_str()
            .unwrap()
            .ends_with("/d/{domain}/e/{permalink}"),
        "{reply}"
    );
}

#[tokio::test]
async fn engram_facts_lists_a_folder_glob() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let keeper = server.token_for("keeper").await;
    write(&server, &keeper, "open", "Deep Note", "notes/deep").await;
    write(&server, &keeper, "open", "Flat Note", "notes").await;
    write(&server, &keeper, "open", "Other Note", "other").await;
    let ask = |folders: Value| {
        let keeper = keeper.clone();
        let server = &server;
        async move {
            let (_, reply) = server
                .ctl(
                    Some(&keeper),
                    tool(
                        "engram_facts",
                        json!({ "domain": "open", "folders": folders }),
                    ),
                )
                .await;
            assert_eq!(reply["ok"], true, "{reply}");
            reply["data"]["facts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["permalink"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
    };
    let one_level = ask(json!(["notes/*"])).await;
    assert_eq!(one_level, vec!["notes/flat-note"], "* stays in one folder");
    let deep = ask(json!(["notes/**"])).await;
    assert_eq!(deep, vec!["notes/deep/deep-note", "notes/flat-note"]);
}

#[tokio::test]
async fn engram_facts_hides_a_domain_the_account_may_not_read() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let out = server.token_for("out").await;
    let (_, hidden) = server
        .ctl(
            Some(&out),
            tool(
                "engram_facts",
                json!({ "domain": "lab", "folders": ["**"] }),
            ),
        )
        .await;
    let (_, unknown) = server
        .ctl(
            Some(&out),
            tool(
                "engram_facts",
                json!({ "domain": "nowhere", "folders": ["**"] }),
            ),
        )
        .await;
    assert_eq!(hidden["ok"], false, "{hidden}");
    let hidden_text = hidden["error"].as_str().unwrap();
    assert!(hidden_text.contains("not registered"), "{hidden}");
    assert_eq!(
        hidden_text.replace("lab", "X"),
        unknown["error"].as_str().unwrap().replace("nowhere", "X"),
        "a hidden domain reads as an unregistered one"
    );
}

#[tokio::test]
async fn engram_facts_caps_and_says_truncated() {
    use crystalline_service::Scope;
    let server = RemoteServer::start(Options::TOKENS).await;
    let keeper = server.token_for("keeper").await;
    for title in ["Cap A", "Cap B", "Cap C", "Cap D"] {
        write(&server, &keeper, "open", title, "cap").await;
    }
    let all = server
        .engine
        .engram_facts_capped("open", &[], &["cap/*".to_string()], &Scope::Unrestricted, 3)
        .await
        .unwrap();
    assert_eq!(all["truncated"], true);
    let permalinks: Vec<&str> = all["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["permalink"].as_str().unwrap())
        .collect();
    assert_eq!(permalinks, vec!["cap/cap-a", "cap/cap-b", "cap/cap-c"]);

    let exact = server
        .engine
        .engram_facts_capped("open", &[], &["cap/*".to_string()], &Scope::Unrestricted, 4)
        .await
        .unwrap();
    assert_eq!(exact["truncated"], false);
    assert_eq!(exact["facts"].as_array().unwrap().len(), 4);
    assert_eq!(crystalline_service::engine::FACTS_CAP, 5000);
}

/// `engram_facts` is a ctl tool only: the router gives it no shape, so a
/// connected machine never forwards it, and an MCP session has no such tool.
#[tokio::test]
async fn engram_facts_is_no_mcp_tool_and_the_router_leaves_it_alone() {
    assert!(crystalline_service::route::shape_of("engram_facts").is_none());
    let server = RemoteServer::start(Options::TOKENS).await;
    let keeper = server.token_for("keeper").await;
    let session = crate::support::McpTestSession::open(&server.addr, Some(&keeper)).await;
    let reply = session
        .call_tool(
            "engram_facts",
            json!({ "domain": "open", "folders": ["**"] }),
        )
        .await;
    assert!(
        reply.contains("error") && !reply.contains("\"facts\""),
        "{reply}"
    );
}

/// A file under `reflections/` is no engram of the domain, whatever
/// `permalink:` it sets, while Reflection is off.
#[tokio::test]
async fn engram_facts_leaves_out_a_file_under_reflections_with_its_own_permalink() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let keeper = server.token_for("keeper").await;
    write(&server, &keeper, "open", "Plain One", "").await;
    let dir = server.file("open", "reflections");
    std::fs::create_dir_all(&dir).unwrap();
    let upper = server.file("open", "Reflections");
    std::fs::create_dir_all(&upper).unwrap();
    std::fs::write(
        upper.join("shouty.md"),
        "---\ntitle: Shouty\npermalink: shouty-page\ntype: note\nstatus: stable\n---\n\n- [fact] hidden\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("sneaky.md"),
        "---\ntitle: Sneaky\npermalink: sneaky-page\ntype: note\nstatus: stable\n---\n\n- [fact] hidden\n",
    )
    .unwrap();
    server.engine.sync(None).await.unwrap();
    let (_, indexed) = server
        .ctl(
            Some(&keeper),
            tool(
                "read_engram",
                json!({ "domain": "open", "identifier": "sneaky-page" }),
            ),
        )
        .await;
    assert_eq!(indexed["ok"], true, "the file is an engram row: {indexed}");
    let (_, reply) = server
        .ctl(
            Some(&keeper),
            tool(
                "engram_facts",
                json!({ "domain": "open", "permalinks": ["sneaky-page", "shouty-page", "plain-one"], "folders": ["**"] }),
            ),
        )
        .await;
    assert_eq!(reply["ok"], true, "{reply}");
    let permalinks: Vec<&str> = reply["data"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["permalink"].as_str().unwrap())
        .collect();
    assert!(permalinks.contains(&"plain-one"), "{reply}");
    assert!(!permalinks.contains(&"sneaky-page"), "{reply}");
    assert!(!permalinks.contains(&"shouty-page"), "{reply}");
}

/// A renamed domain answers under its old name, and a hidden one is still
/// the unknown-domain error.
#[tokio::test]
async fn engram_facts_resolves_an_old_domain_name_and_still_hides_a_private_one() {
    use crystalline_core::config::NameOrigin;
    use crystalline_service::Scope;
    let server = RemoteServer::start(Options::TOKENS).await;
    let keeper = server.token_for("keeper").await;
    write(&server, &keeper, "open", "Old Name Note", "").await;
    server
        .engine
        .rename_domain_local("open", "opened", NameOrigin::Explicit, &Scope::Unrestricted)
        .await
        .unwrap();
    let (_, reply) = server
        .ctl(
            Some(&keeper),
            tool(
                "engram_facts",
                json!({ "domain": "open", "permalinks": ["old-name-note"] }),
            ),
        )
        .await;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["data"]["domain"], "opened");
    assert_eq!(
        reply["data"]["facts"].as_array().unwrap().len(),
        1,
        "{reply}"
    );

    let out = server.token_for("out").await;
    let (_, hidden) = server
        .ctl(
            Some(&out),
            tool(
                "engram_facts",
                json!({ "domain": "lab", "folders": ["**"] }),
            ),
        )
        .await;
    assert_eq!(hidden["ok"], false, "{hidden}");
    assert!(
        hidden["error"].as_str().unwrap().contains("not registered"),
        "{hidden}"
    );
}

/// The host folder of the connected source `name` on `machine`.
fn host_dir(machine: &LocalMachine, name: &str) -> std::path::PathBuf {
    crystalline_remote::load_sources(&machine.remote_dir())
        .unwrap()
        .sources
        .into_iter()
        .find(|s| s.name == name)
        .unwrap()
        .host_dir(&machine.remote_dir())
}

#[tokio::test]
async fn remote_facts_reads_cited_engrams_from_a_connected_server() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let keeper = server.token_for("keeper").await;
    write(&server, &keeper, "open", "Fact One", "").await;
    write(&server, &keeper, "open", "Deep Note", "notes/deep").await;
    let (_, read) = server
        .ctl(
            Some(&keeper),
            tool(
                "read_engram",
                json!({ "domain": "open", "identifier": "fact-one" }),
            ),
        )
        .await;
    let checksum = read["data"]["checksum"].as_str().unwrap().to_string();
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "team", "keeper").await;
    machine.mount();

    let answer = machine
        .engine
        .remote_facts_by_local(&[
            ("open", &["fact-one"], &["notes/**"]),
            ("nowhere", &["x"], &[]),
        ])
        .await;
    let open = &answer["facts"]["open"];
    assert_eq!(open["fact-one"]["checksum"], checksum.as_str(), "{answer}");
    assert_eq!(open["fact-one"]["title"], "Fact One", "{answer}");
    assert!(open["fact-one"]["mtime"].is_i64(), "{answer}");
    assert!(open["notes/deep/deep-note"].is_object(), "{answer}");
    assert_eq!(answer["locals"]["open"], "open", "the key maps back");
    assert!(
        answer["facts"]["nowhere"].is_null(),
        "not mounted: {answer}"
    );
    assert_eq!(answer["notes"], json!([]), "{answer}");
}

#[tokio::test]
async fn remote_facts_marks_an_unreachable_server_and_returns_in_time() {
    let deadline = Duration::from_millis(300);
    let machine = LocalMachine::start_with_deadline(deadline.as_millis() as u64).await;
    let app = axum::Router::new().route(
        "/api/v1/ctl",
        axum::routing::post(|| async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            axum::Json(json!({ "v": 1, "ok": true, "data": {} }))
        }),
    );
    crate::routing::connect_fake(&machine, "slow", "drafts", app).await;
    machine.mount();

    let started = Instant::now();
    let answer = machine
        .engine
        .remote_facts_by_local(&[("drafts", &["a-note"], &[])])
        .await;
    let elapsed = started.elapsed();
    assert!(elapsed < deadline + Duration::from_secs(1), "{elapsed:?}");
    assert!(answer["facts"]["drafts"].is_null(), "{answer}");
    let notes = answer["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1, "{answer}");
    assert!(notes[0].as_str().unwrap().starts_with("slow "), "{answer}");
    assert_eq!(answer["templates"], json!({}), "{answer}");
}

#[tokio::test]
async fn remote_facts_names_an_older_server() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "team", "keeper").await;
    machine.mount();
    server.play(Play::Before039);

    let answer = machine
        .engine
        .remote_facts_by_local(&[("open", &["open-note"], &[]), ("lab", &[], &["**"])])
        .await;
    assert!(answer["facts"]["open"].is_null(), "{answer}");
    assert!(answer["facts"]["lab"].is_null(), "{answer}");
    assert_eq!(
        answer["notes"],
        json!([
            "team runs an older Crystalline and cannot report its engrams; update it to 0.39.0"
        ]),
        "one note for the server, not one per domain"
    );
}

#[tokio::test]
async fn remote_facts_caches_the_web_template() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let machine = LocalMachine::start(false).await;
    machine.connect(&server, "team", "keeper").await;
    machine.mount();
    let host = host_dir(&machine, "team");
    assert_eq!(crystalline_remote::read_web_template(&host), None);

    let answer = machine
        .engine
        .remote_facts_by_local(&[("open", &["open-note"], &[])])
        .await;
    let key = crystalline_remote::server_key(&server.origin());
    let template = answer["templates"][&key].as_str().unwrap().to_string();
    assert!(template.ends_with("/d/{domain}/e/{permalink}"), "{answer}");
    assert_eq!(
        crystalline_remote::read_web_template(&host).as_deref(),
        Some(template.as_str())
    );
    let kept = std::fs::read(host.join(crystalline_remote::WEB_FILE)).unwrap();

    // The server goes down: both its domains are unknown, one note says so,
    // and the kept template is neither rewritten nor removed.
    server.stop().await;
    let answer = machine
        .engine
        .remote_facts_by_local(&[("open", &["open-note"], &[]), ("lab", &[], &["**"])])
        .await;
    assert!(answer["facts"]["open"].is_null(), "{answer}");
    assert!(answer["facts"]["lab"].is_null(), "{answer}");
    let notes = answer["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1, "{answer}");
    assert!(
        notes[0]
            .as_str()
            .unwrap()
            .starts_with("team cannot be reached right now"),
        "{answer}"
    );
    assert_eq!(answer["templates"], json!({}), "{answer}");
    assert_eq!(
        std::fs::read(host.join(crystalline_remote::WEB_FILE)).unwrap(),
        kept
    );
}

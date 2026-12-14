//! The remote `engram_facts` tool: the checksum, title, status and mtime of
//! the engrams a connected machine's reflection cites or covers.

use serde_json::{Value, json};

use crate::fixture::{Options, RemoteServer};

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

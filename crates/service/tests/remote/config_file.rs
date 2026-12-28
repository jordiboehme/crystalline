//! Who is told about the config file of this machine: its path, and why it
//! cannot be read, reach the machine owner only (the control socket and MCP
//! over stdio). Every other door says neither, and no door shows a value out
//! of the file. Each test looks through the whole answer as it is on the wire.

use crystalline_service::control::answer_for_test;
use crystalline_service::mcp::McpServer;
use serde_json::{Value, json};

use crate::fixture::{Options, PASSWORD, RemoteServer};
use crate::parity::Wire;
use crate::support::McpTestSession;

/// A file that does not load, with a secret where a block belongs.
const BROKEN: &str = "domains: {}\ndatabase: postgres://u:hunter2@h/db\n";

/// What the reason for [`BROKEN`] says, without the value.
const REASON: &str = "database: invalid type: string, expected struct";

/// What a caller who is not the owner reads instead of a refused write's path
/// and reason.
const NEUTRAL: &str = "the server's config file cannot be read, so it is left as it is; the \
                       server's log has the details";

fn write_config(server: &RemoteServer, text: &str) {
    std::fs::write(server.tmp.path().join("config.yaml"), text).unwrap();
}

/// The config file's path as a JSON answer spells it.
fn path_of(server: &RemoteServer) -> String {
    let quoted = json!(server.tmp.path().join("config.yaml")).to_string();
    quoted.trim_matches('"').to_string()
}

async fn socket(server: &RemoteServer, request: Value) -> String {
    answer_for_test(server.engine.clone(), &request)
        .await
        .to_string()
}

async fn stdio(server: &RemoteServer, unattended: bool, tool: &str, args: Value) -> String {
    let served = McpServer::new(server.engine.clone()).with_unattended(unattended);
    let params = json!({
        "name": tool,
        "arguments": args,
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": { "name": "config-file-test", "version": "1.0.0" },
        },
    });
    Wire::over(served)
        .call(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params }))
        .await
        .to_string()
}

async fn http(server: &RemoteServer, token: Option<&str>, tool: &str, args: Value) -> String {
    McpTestSession::open(&server.addr, token)
        .await
        .call_tool(tool, args)
        .await
}

async fn remote_ctl(server: &RemoteServer, token: &str, tool: &str, args: Value) -> String {
    let request = json!({ "v": 1, "cmd": "tool", "tool": tool, "args": args });
    server.ctl(Some(token), request).await.1.to_string()
}

/// One JSON API request as the signed in admin, answered as its body.
async fn rest(
    server: &RemoteServer,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> String {
    let login = server
        .http
        .post(format!("{}/api/v1/auth/login", server.base()))
        .json(&json!({ "name": "boss", "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200, "the admin signs in");
    let cookies = login
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok()?.split(';').next().map(str::to_string))
        .collect::<Vec<_>>()
        .join("; ");
    let csrf = login.json::<Value>().await.unwrap()["csrf"]
        .as_str()
        .unwrap()
        .to_string();
    let mut request = server
        .http
        .request(method, format!("{}/api/v1{path}", server.base()))
        .header("cookie", cookies)
        .header("x-csrf-token", csrf);
    if let Some(body) = body {
        request = request.json(&body);
    }
    request.send().await.unwrap().text().await.unwrap()
}

/// Neither the path nor the reason is anywhere in `answer`.
fn assert_silent(server: &RemoteServer, door: &str, answer: &str) {
    for secret in [
        path_of(server).as_str(),
        server.tmp.path().file_name().unwrap().to_str().unwrap(),
        "config.yaml",
        "invalid type",
        "expected struct",
        "hunter2",
    ] {
        assert!(!answer.contains(secret), "{door} says {secret}: {answer}");
    }
}

/// A write of the configuration over a file that cannot be read is refused at
/// every door. The owner reads which file and why, everybody else that the
/// server's log has the details, and nobody a value out of the file.
#[tokio::test]
async fn a_refused_settings_change_names_the_config_file_to_the_owner_only() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let open = RemoteServer::start(Options::OPEN).await;
    let boss = server.token_for("boss").await;
    write_config(&server, BROKEN);
    write_config(&open, BROKEN);
    let set = json!({ "set": { "service.response_format": "json" } });

    for (door, answer) in [
        (
            "ctl configure",
            socket(
                &server,
                json!({
                    "cmd": "configure", "action": "set",
                    "key": "service.response_format", "value": "json",
                }),
            )
            .await,
        ),
        (
            "ctl unset",
            socket(
                &server,
                json!({ "cmd": "configure", "action": "unset", "key": "service.response_format" }),
            )
            .await,
        ),
        (
            "ctl domain_remove",
            socket(&server, json!({ "cmd": "domain_remove", "domain": "open" })).await,
        ),
        (
            "stdio configure",
            stdio(&server, false, "configure", set.clone()).await,
        ),
    ] {
        let said = format!(
            "the config file {} cannot be read: {REASON}",
            path_of(&server)
        );
        assert!(answer.contains(&said), "{door}: {answer}");
        assert!(answer.contains("left as it is"), "{door}: {answer}");
        assert!(!answer.contains("hunter2"), "{door}: {answer}");
    }

    let create = json!({ "mode": "virtual", "name": "ideas" });
    for (door, server, answer) in [
        (
            "HTTP MCP, open tier",
            &open,
            http(&open, None, "configure", set.clone()).await,
        ),
        (
            "HTTP MCP, admin",
            &server,
            http(&server, Some(&boss), "configure", set.clone()).await,
        ),
        (
            "HTTP MCP, admin, add_domain",
            &server,
            http(
                &server,
                Some(&boss),
                "add_domain",
                json!({ "domain": "ideas", "virtual": true }),
            )
            .await,
        ),
        (
            "remote ctl, admin",
            &server,
            remote_ctl(&server, &boss, "configure", set.clone()).await,
        ),
        (
            "REST create",
            &server,
            rest(&server, reqwest::Method::POST, "/domains", Some(create)).await,
        ),
        (
            "REST delete",
            &server,
            rest(&server, reqwest::Method::DELETE, "/domains/open", None).await,
        ),
    ] {
        assert_silent(server, door, &answer);
        assert!(answer.contains(NEUTRAL), "{door}: {answer}");
    }

    // An unattended run over stdio may be refused for other reasons first; it
    // is told nothing of the file either way.
    let run = stdio(&server, true, "configure", set).await;
    assert_silent(&server, "unattended stdio", &run);
}

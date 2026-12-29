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
    over(served, tool, args).await
}

/// One tool call to `served`, answered as the message on its wire.
async fn over(served: McpServer, tool: &str, args: Value) -> String {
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

/// One JSON API request as the signed in `account`, answered as its body.
async fn rest(
    server: &RemoteServer,
    account: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> String {
    let login = server
        .http
        .post(format!("{}/api/v1/auth/login", server.base()))
        .json(&json!({ "name": account, "password": PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200, "{account} signs in");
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

    // It loads the file the way a start does, so the sentence is that one.
    let said = format!("failed to load config {}: ", path_of(&server));
    let folder = server.tmp.path().join("open");
    for register in [
        json!({ "cmd": "domain_register", "kind": "virtual", "name": "ideas" }),
        json!({ "cmd": "domain_register", "kind": "file", "name": "ideas", "path": folder }),
    ] {
        let answer = socket(&server, register).await;
        assert!(answer.contains(&said), "{answer}");
        assert!(answer.contains(REASON), "{answer}");
        assert!(!answer.contains("hunter2"), "{answer}");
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
            rest(
                &server,
                "boss",
                reqwest::Method::POST,
                "/domains",
                Some(create),
            )
            .await,
        ),
        (
            "REST delete",
            &server,
            rest(
                &server,
                "boss",
                reqwest::Method::DELETE,
                "/domains/open",
                None,
            )
            .await,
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

/// The JSON-RPC message in a raw HTTP answer, without the headers.
fn message(raw: &str) -> String {
    raw.lines()
        .map(|line| line.strip_prefix("data: ").unwrap_or(line).trim())
        .find(|line| line.starts_with('{'))
        .unwrap_or_else(|| panic!("no message in:\n{raw}"))
        .to_string()
}

fn browse(domain: &str) -> Value {
    json!({ "domain": domain })
}

/// An unknown domain, asked for at every door: the owner reads which file the
/// name was looked up in, or why that file cannot be read. Every other door,
/// an admin's too, answers what it always did.
#[tokio::test]
async fn an_unknown_domain_names_the_config_file_to_the_owner_only() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let open = RemoteServer::start(Options::OPEN).await;
    let boss = server.token_for("boss").await;
    let good = std::fs::read_to_string(server.tmp.path().join("config.yaml")).unwrap();

    for broken in [true, false] {
        for one in [&server, &open] {
            write_config(one, if broken { BROKEN } else { &good });
        }
        let path = path_of(&server);
        let (start, end) = if broken {
            (
                format!(
                    "domain 'nope' cannot be looked up: the config file {path} cannot be read: \
                     {REASON}"
                ),
                "; known domains: [open, lab, team, platform]".to_string(),
            )
        } else {
            (
                "domain 'nope' not registered; registered: [open, lab, team, platform]".into(),
                format!("; config file: {path}"),
            )
        };
        for (door, answer) in [
            (
                "ctl tool",
                socket(
                    &server,
                    json!({ "cmd": "tool", "tool": "browse_domain", "args": browse("nope") }),
                )
                .await,
            ),
            (
                "ctl sync",
                socket(&server, json!({ "cmd": "sync", "domain": "nope" })).await,
            ),
            (
                "stdio",
                stdio(&server, false, "browse_domain", browse("nope")).await,
            ),
        ] {
            assert!(answer.contains(&start), "{door}, broken {broken}: {answer}");
            assert!(answer.contains(&end), "{door}, broken {broken}: {answer}");
            assert!(!answer.contains("hunter2"), "{door}: {answer}");
        }

        for (door, server, answer) in [
            (
                "unattended stdio",
                &server,
                stdio(&server, true, "browse_domain", browse("nope")).await,
            ),
            (
                "ctl, a loop's runner",
                &server,
                socket(
                    &server,
                    json!({
                        "cmd": "automation_lease_take", "loop": "reflect",
                        "domain": "nope", "runner": "claude",
                    }),
                )
                .await,
            ),
            (
                "HTTP MCP, open tier",
                &open,
                http(&open, None, "browse_domain", browse("nope")).await,
            ),
            (
                "HTTP MCP, admin",
                &server,
                http(&server, Some(&boss), "browse_domain", browse("nope")).await,
            ),
            (
                "remote ctl, admin",
                &server,
                remote_ctl(&server, &boss, "browse_domain", browse("nope")).await,
            ),
            (
                "REST, admin",
                &server,
                rest(
                    &server,
                    "boss",
                    reqwest::Method::GET,
                    "/domains/nope/tree",
                    None,
                )
                .await,
            ),
        ] {
            assert_silent(server, door, &answer);
            assert!(
                answer.contains("domain 'nope' not registered; registered: ["),
                "{door}, broken {broken}: {answer}"
            );
        }
    }
}

/// Over HTTP a domain the caller may not see and a name nobody registered
/// answer the same bytes apart from the name, with a broken file too.
#[tokio::test]
async fn a_hidden_domain_and_an_unknown_one_stay_alike_over_a_broken_config_file() {
    let server = RemoteServer::start(Options::TOKENS).await;
    let out = server.token_for("out").await;
    let good = std::fs::read_to_string(server.tmp.path().join("config.yaml")).unwrap();
    for text in [BROKEN, &good] {
        write_config(&server, text);
        let mut answers = Vec::new();
        for name in ["lab", "zzz"] {
            let mcp = message(&http(&server, Some(&out), "browse_domain", browse(name)).await);
            let ctl = remote_ctl(&server, &out, "browse_domain", browse(name)).await;
            let api = rest(
                &server,
                "out",
                reqwest::Method::GET,
                &format!("/domains/{name}/tree"),
                None,
            )
            .await;
            for (door, answer) in [("HTTP MCP", &mcp), ("remote ctl", &ctl), ("REST", &api)] {
                assert_silent(&server, door, answer);
                assert!(answer.contains(&format!("'{name}'")), "{door}: {answer}");
            }
            answers.push([mcp, ctl, api].map(|answer| answer.replace(name, "<name>")));
        }
        assert_eq!(answers[0], answers[1]);
    }
}

/// With the configuration in the database, config.yaml is the base under it.
/// Two answers say that something comes from there: the owner reads where the
/// file is, a caller over HTTP only that it is the server's.
#[tokio::test]
async fn the_base_config_file_is_named_to_the_owner_only() {
    use crystalline_core::config::{AuthConfig, DomainEntry, GlobalConfig, SearchConfig};
    use crystalline_engine::persisted::{MemoryDocument, PersistedConfig};
    use crystalline_service::rest::{AuthStore, Role};

    let _scratch = crate::support::ScratchStateDir::acquire();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.yaml");
    let mut base = GlobalConfig {
        search: Some(SearchConfig {
            salience_weight: None,
            retired_weight: Some(0.1),
        }),
        auth: Some(AuthConfig {
            mcp: Some(true),
            ..AuthConfig::default()
        }),
        ..GlobalConfig::default()
    };
    base.domains
        .insert("base-only".into(), DomainEntry::virtual_domain());
    crystalline_core::config::save_yaml(&path, &base).unwrap();
    let store = crystalline_index::TursoStore::open_in_memory()
        .await
        .unwrap();
    let engine = crystalline_service::engine::Engine::new(
        std::sync::Arc::new(crystalline_index::StoreLock::new(store)),
        GlobalConfig::default(),
        None,
        Some(path.clone()),
    )
    .with_state_dir(tmp.path().join("state"))
    .with_persisted(
        PersistedConfig::Document {
            doc: std::sync::Arc::new(MemoryDocument::default()),
            base: Some(path.clone()),
        },
        Some(base),
    )
    .unwrap();
    let engine = std::sync::Arc::new(engine);
    let quoted = json!(path).to_string();
    let path = quoted.trim_matches('"');
    let auth = AuthStore::open(&tmp.path().join("web-auth.db"))
        .await
        .unwrap();
    auth.add_user("boss", "boss", None, Role::Admin, PASSWORD)
        .await
        .unwrap();
    let token = auth.issue_mcp_token("boss", "test").await.unwrap().token;
    let router = crystalline_service::daemon::http_router(
        engine.clone(),
        Default::default(),
        &[],
        std::sync::Arc::new(auth),
        None,
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = router.into_make_service_with_connect_info::<std::net::SocketAddr>();
    let serving = tokio::spawn(async move { axum::serve(listener, router).await });

    let note =
        format!("the value comes from config.yaml at {path}, which this command does not change");
    let unset = json!({ "cmd": "configure", "action": "unset", "key": "search.retired_weight" });
    let answer = answer_for_test(engine.clone(), &unset).await.to_string();
    assert!(answer.contains(&note), "ctl configure: {answer}");
    // Over HTTP `configure` answers the settings, without this note.
    let unset = json!({ "unset": ["search.retired_weight"] });
    let http = McpTestSession::open(&addr, Some(&token)).await;
    let answer = http.call_tool("configure", unset).await.to_string();
    assert!(answer.contains("search.retired_weight"), "{answer}");
    assert!(!answer.contains(path), "HTTP configure: {answer}");

    let refused = format!("domain 'base-only' comes from config.yaml at {path}; edit that file");
    let remove = json!({ "domain": "base-only" });
    let request = json!({ "cmd": "domain_remove", "domain": "base-only" });
    let answer = answer_for_test(engine.clone(), &request).await.to_string();
    assert!(answer.contains(&refused), "ctl remove: {answer}");
    let owner = McpServer::new(engine.clone());
    let answer = over(owner, "remove_domain", remove.clone()).await;
    assert!(answer.contains(&refused), "stdio remove: {answer}");
    let answer = http.call_tool("remove_domain", remove).await.to_string();
    assert!(
        answer.contains("domain 'base-only' comes from the server's config.yaml; edit that file"),
        "HTTP remove: {answer}"
    );
    assert!(!answer.contains(path), "HTTP remove: {answer}");
    serving.abort();
}

/// The owner's `status` names the config file the daemon reads. The report
/// behind it, which other doors may use, and the `status` a connected
/// machine gets do not, not even for an admin.
#[tokio::test]
async fn status_names_the_config_file_on_the_socket_only() {
    let server = RemoteServer::start(Options::TOKENS).await;
    write_config(&server, "domains: {}\n");
    let boss = server.token_for("boss").await;
    let answer: Value =
        serde_json::from_str(&socket(&server, json!({ "cmd": "status" })).await).unwrap();
    assert_eq!(
        answer["data"]["config_path"],
        json!(crystalline_service::shaping::canonical_config_path(
            &server.tmp.path().join("config.yaml")
        )),
        "{answer}"
    );
    let report = server.engine.status_report().await.unwrap();
    assert!(!report.to_string().contains("config.yaml"), "{report}");
    let (_, remote) = server
        .ctl(Some(&boss), json!({ "v": 1, "cmd": "status" }))
        .await;
    assert_eq!(remote["data"]["admin"], true, "{remote}");
    assert_silent(&server, "remote ctl status", &remote.to_string());
}

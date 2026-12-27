//! One day on a real daemon, with every kind of use that is measured, and
//! with names that are easy to find again in what was sent.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::blocking::{Client, RequestBuilder};
use serde_json::{Value, json};

use crate::otlp::Receiver;
use crate::pg_owner::{Serve, run_with_stdin};
use crate::service::Env;

use super::{ENDPOINT, INTERVAL, ON, wait_until};

const LOGIN: &str = "quillfeather";
const DISPLAY: &str = "Wilhelmina Zornblatt";
const PASSWORD: &str = "plumtart-and-custard";
const AGENT: &str = "zwirnspule";
pub(super) const DOMAIN: &str = "marzipanwerk";
const TITLE: &str = "Kandelaber Ledger";
const PERMALINK: &str = "kandelaber-ledger";
/// Stands in the text of the engram and is what everybody searches for.
const WORD: &str = "xylophonquarz";
/// It is no host of anybody. The daemon reaches it through a proxy, which is
/// the stand-in on this machine, so nothing ever asks a name server for it.
const GITHUB: &str = "github.quarzhammer.example";
const GITHUB_TOKEN: &str = "ghp_butterscotch";
const AWS_ACCOUNT: &str = "604938172655";
const UNKNOWN_PATH: &str = "whirlygig-7731";
const UNKNOWN_TOOL: &str = "summon_kraken";
const REQUEST_ID: &str = "snorkelfish-0042";
/// A program that is nobody's name, which is sent.
pub(super) const PROGRAM: &str = "porthole-client";

/// What must never be sent. Each of them is used in [`Day::live`], and none
/// of them could be there by chance.
pub(super) const PRIVATE: &[&str] = &[
    LOGIN,
    "wilhelmina",
    "zornblatt",
    PASSWORD,
    AGENT,
    "kandelaber",
    WORD,
    "quarzhammer",
    GITHUB_TOKEN,
    AWS_ACCOUNT,
    "arn:aws",
    UNKNOWN_PATH,
    UNKNOWN_TOOL,
    REQUEST_ID,
    // The start of every token of an account and of an agent.
    "cmt_",
    "cag_",
];

/// The daemon, its receiver and the credentials of the person and the agent.
pub(super) struct Day {
    pub serve: Serve,
    pub receiver: Receiver,
    outside: Outside,
    http: Client,
    person: String,
    agent: String,
}

impl Day {
    /// Start a daemon in `env` that sends its metrics to `receiver`, with
    /// `vars` on top.
    pub fn begin(env: Env, receiver: Receiver, vars: &[(&str, &str)]) -> (Env, Day) {
        let env = env
            .with_var("CRYSTALLINE_AUTH_MCP", "true")
            .with_var("CRYSTALLINE_SERVICE_RESPONSE_FORMAT", "json");
        env.setup_domain(DOMAIN);
        let (ok, out, err) = run_with_stdin(
            &env,
            &[
                "users",
                "add",
                LOGIN,
                "--display",
                DISPLAY,
                "--role",
                "admin",
                "--password-stdin",
            ],
            &format!("{PASSWORD}\n"),
        );
        assert!(ok, "{out}{err}");
        let person = token(&env, &["users", "mcp-token", LOGIN], "cmt_");
        let agent = token(&env, &["agents", "add", AGENT, "--loops", "evolve"], "cag_");

        let outside = Outside::start();
        let github = format!("http://{GITHUB}");
        let mut all = vec![
            ON,
            (INTERVAL, "500"),
            // No visit but the ones that happen.
            ("CRYSTALLINE_TEST_METRICS_SAMPLE", ""),
            ("CRYSTALLINE_METRICS_USAGE", "true"),
            ("CRYSTALLINE_GITHUB_ENABLED", "true"),
            ("CRYSTALLINE_GITHUB_API_URL", &github),
            ("CRYSTALLINE_EMBEDDINGS_PROVIDER", "openai-compatible"),
            ("CRYSTALLINE_EMBEDDINGS_MODEL", "stand-in"),
            ("CRYSTALLINE_EMBEDDINGS_ENDPOINT", &outside.url),
            // Everything that is not on this machine ends at the stand-in.
            ("HTTP_PROXY", &outside.url),
            ("http_proxy", &outside.url),
            ("HTTPS_PROXY", &outside.url),
            ("https_proxy", &outside.url),
            ("NO_PROXY", "127.0.0.1"),
            ("no_proxy", "127.0.0.1"),
        ];
        let url = receiver.url();
        all.push((ENDPOINT, &url));
        all.extend_from_slice(vars);
        let mut serve = super::serve(&env, "info", &all);
        serve.wait_ready();
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap();
        let day = Day {
            serve,
            receiver,
            outside,
            http,
            person,
            agent,
        };
        (env, day)
    }

    /// Do everything once: over MCP, in the web UI, as a runner of a loop and
    /// against GitHub. Each step is checked, because a name that was never
    /// used proves nothing.
    pub fn live(&self) {
        // One program is called like its user, the other one is not.
        let written = self.write_engram("Quillfeather Desk");
        assert_eq!(written["result"]["isError"], false, "{written}");
        let found = self.search_over_mcp(PROGRAM);
        assert!(found.to_string().contains(PERMALINK), "{found}");
        let no_tool = self.tool(PROGRAM, UNKNOWN_TOOL, json!({}));
        assert!(no_tool["error"]["code"].is_i64(), "{no_tool}");

        self.read_on_the_web();
        self.run_the_loop();

        let (status, _) = json_of(self.http.get(self.api(UNKNOWN_PATH)));
        assert!((400..500).contains(&status), "{status}");
        let asked = self.outside.asked();
        assert!(
            asked.iter().any(|url| url.contains(GITHUB)),
            "GitHub was never asked: {asked:?}"
        );
    }

    pub fn write_engram(&self, program: &str) -> Value {
        let content = format!("# {TITLE}\n\n- [fact] the {WORD} hangs in the hall\n");
        let engram = json!({ "domain": DOMAIN, "title": TITLE, "content": content });
        self.tool(program, "write_engram", engram)
    }

    pub fn search_over_mcp(&self, program: &str) -> Value {
        self.tool(program, "search_engrams", json!({ "query": WORD }))
    }

    /// Sign in, search, open the engram and give GitHub a token it refuses.
    fn read_on_the_web(&self) {
        let login = json!({ "name": LOGIN, "password": PASSWORD });
        let answer = self.http.post(self.api("auth/login")).json(&login).send();
        let answer = answer.unwrap();
        assert_eq!(answer.status(), 200);
        let cookies: Vec<String> = answer
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|cookie| cookie.to_str().ok()?.split(';').next().map(String::from))
            .collect();
        let cookies = cookies.join("; ");
        let signed_in: Value = answer.json().unwrap();
        let csrf = signed_in["csrf"].as_str().unwrap();

        for path in [
            format!("search?q={WORD}"),
            format!("domains/{DOMAIN}/engrams/{PERMALINK}"),
        ] {
            let request = self
                .http
                .get(self.api(&path))
                .header("cookie", &cookies)
                .header("x-crystalline-opened", "1")
                .header("x-request-id", REQUEST_ID);
            let (status, answer) = json_of(request);
            assert_eq!(status, 200, "{path}: {answer}");
            assert!(answer.to_string().contains(TITLE), "{path}: {answer}");
        }

        let request = self
            .http
            .post(self.api("settings/github/token"))
            .header("cookie", &cookies)
            .header("x-csrf-token", csrf)
            .json(&json!({ "token": GITHUB_TOKEN }));
        let (status, answer) = json_of(request);
        assert!(status >= 400, "GitHub refuses the token: {answer}");
    }

    /// The agent asks for work, and a run ends that used two models. One is
    /// the example of the docs, so whoever writes a runner can trust it. The
    /// id of the other one holds the number of an AWS account.
    fn run_the_loop(&self) {
        let asked = json!({ "cmd": "automation_status", "domains": [DOMAIN] });
        let status = self.ctl(&self.agent, asked);
        assert_eq!(status["data"]["domains"][0]["domain"], DOMAIN, "{status}");

        let take = json!({
            "cmd": "automation_lease_take", "domain": DOMAIN, "runner": AGENT,
        });
        let lease = self.ctl(&self.person, take);
        let mut record = documented_record();
        record["domain"] = DOMAIN.into();
        record["token"] = lease["data"]["token"].clone();
        let report = &mut record["report"];
        report["summary"] = format!("{DISPLAY} was here.").into();
        let used = report["usage"][0].clone();
        let mut hidden = used.clone();
        hidden["model"] = format!(
            "arn:aws:bedrock:eu-central-1:{AWS_ACCOUNT}:application-inference-profile/{AGENT}"
        )
        .into();
        report["usage"].as_array_mut().unwrap().push(hidden.clone());
        self.ctl(&self.person, record);

        hidden["model"] = "other".into();
        let asked = json!({ "cmd": "automation_runs", "domain": DOMAIN });
        let runs = self.ctl(&self.person, asked);
        let kept = &runs["data"]["runs"][0]["usage"];
        assert_eq!(*kept, json!([used, hidden]), "{runs}");
    }

    /// A command of the evolve loop, which must be answered well.
    fn ctl(&self, token: &str, mut request: Value) -> Value {
        request["v"] = 1.into();
        request["loop"] = "evolve".into();
        let sent = self.http.post(self.api("ctl")).bearer_auth(token);
        let (_, answer) = json_of(sent.json(&request));
        assert_eq!(answer["ok"], true, "{request}: {answer}");
        answer
    }

    /// One tool call of the person through `program`, in a request that needs
    /// no session.
    fn tool(&self, program: &str, tool: &str, arguments: Value) -> Value {
        const VERSION: &str = "2026-07-28";
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": { "name": program, "version": "1.0" },
                },
            },
        });
        let answer = self
            .http
            .post(format!("http://{}/", self.serve.addr))
            .bearer_auth(&self.person)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", VERSION)
            .header("mcp-method", "tools/call")
            .header("mcp-name", tool)
            .header("x-request-id", REQUEST_ID)
            .json(&request)
            .send()
            .unwrap()
            .text()
            .unwrap();
        // One object, or one in the data of an event stream.
        answer
            .lines()
            .map(|line| line.strip_prefix("data:").unwrap_or(line).trim())
            .find_map(|line| serde_json::from_str(line).ok())
            .unwrap_or_else(|| panic!("{tool} was answered with {answer:?}"))
    }

    fn api(&self, path: &str) -> String {
        format!("http://{}/api/v1/{path}", self.serve.addr)
    }

    pub fn wait_until_sent(&self, metric: &str) {
        wait_until(&format!("sent {metric}"), &self.serve, || {
            !self.receiver.points(metric).is_empty()
        });
    }

    /// Which of `words` are in what was sent, as bytes or as text.
    pub fn sent_of<'a>(&self, words: &[&'a str]) -> Vec<&'a str> {
        let raw = String::from_utf8_lossy(&self.receiver.raw()).to_lowercase();
        // The bytes are searched as they came, so they must not be packed.
        assert!(!raw.contains("content-encoding"), "the metrics are packed");
        let text = self.receiver.text().to_lowercase();
        let sent = |word: &&&str| {
            let word = word.to_lowercase();
            raw.contains(&word) || text.contains(&word)
        };
        words.iter().filter(sent).copied().collect()
    }
}

/// The request that records a run, as docs/automation.md shows it.
fn documented_record() -> Value {
    let docs = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/automation.md");
    let docs = std::fs::read_to_string(docs).unwrap();
    let mut examples = docs.split("```json\n").skip(1);
    let example = examples
        .find(|example| example.contains("\"automation_run_record\""))
        .expect("the docs show how to record a run");
    let (example, _) = example.split_once("```").unwrap();
    serde_json::from_str(example).expect("the example is JSON")
}

/// The token with this `prefix` that a command prints.
fn token(env: &Env, args: &[&str], prefix: &str) -> String {
    let (ok, out, err) = env.run_full(args);
    assert!(ok, "{out}{err}");
    out.split_whitespace()
        .find(|word| word.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix} in {out}"))
        .to_string()
}

fn json_of(request: RequestBuilder) -> (u16, Value) {
    let answer = request.send().unwrap();
    let status = answer.status().as_u16();
    (status, answer.json().unwrap_or(Value::Null))
}

/// Everything outside of the daemon but the receiver: the model that makes
/// the vectors, and a proxy that answers for GitHub with a refusal.
struct Outside {
    url: String,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Outside {
    fn start() -> Outside {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let seen = Arc::clone(&seen);
                std::thread::spawn(move || answer(stream, &seen));
            }
        });
        Outside { url, asked }
    }

    /// The addresses that were asked for, whole when the caller took this for
    /// its proxy.
    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

/// Answer one request and close the connection.
fn answer(mut stream: TcpStream, asked: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut request = Vec::new();
    let mut chunk = [0; 8192];
    let (head, body) = loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(());
        }
        request.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&request);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, length)| length.trim().parse().unwrap());
        if body.len() >= length {
            break (head.to_string(), body.to_string());
        }
    };
    let url = head.split_whitespace().nth(1).unwrap_or_default();
    asked.lock().unwrap().push(url.to_string());
    let (status, answer) = if url.ends_with("/embeddings") {
        let request: Value = serde_json::from_str(&body).unwrap();
        let texts = request["input"].as_array().map_or(0, Vec::len);
        let vector = vec![0.05; 384];
        let data: Vec<Value> = (0..texts)
            .map(|index| json!({ "index": index, "embedding": vector }))
            .collect();
        ("200 OK", json!({ "data": data }))
    } else {
        ("403 Forbidden", json!({ "message": "Forbidden" }))
    };
    let answer = answer.to_string();
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nx-ratelimit-resource: core\r\n\
         x-ratelimit-remaining: 41\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
        answer.len()
    )
}

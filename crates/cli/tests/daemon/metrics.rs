//! Metrics from a real daemon to a receiver on this machine: they are sent,
//! the last ones at the stop too, and a receiver that does not work holds
//! neither the start nor the stop.
//!
//! The library sends nothing while no number was recorded, so every daemon
//! here records one by itself ([`SAMPLE`], debug builds only).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use base64::Engine as _;

use crystalline_core::metrics::SPECS;

use crate::otlp::{Behaviour, Receiver};
use crate::pg_owner::Serve;
use crate::service::{Env, PgScratch};

use self::day::{DOMAIN, Day, PRIVATE, PROGRAM};

mod day;

/// Makes the daemon count this many visits right after metrics started.
const SAMPLE: (&str, &str) = ("CRYSTALLINE_TEST_METRICS_SAMPLE", "7");
const SAMPLED: &str = "crystalline.users.visits";

const ON: (&str, &str) = ("CRYSTALLINE_METRICS", "otlp");
const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
const HEADERS: &str = "OTEL_EXPORTER_OTLP_HEADERS";
const INTERVAL: &str = "OTEL_METRIC_EXPORT_INTERVAL";

/// What the stop logs when its 2 seconds were not enough.
const LOST: &str = "the last metrics were not sent in time";

/// Long enough for a busy machine. Only a test that fails waits this long.
const PATIENCE: Duration = Duration::from_secs(30);

fn serve(env: &Env, log: &str, vars: &[(&str, &str)]) -> Serve {
    // The receiver is on this machine, whatever proxy the shell names.
    let mut all = vec![SAMPLE, ("NO_PROXY", "*")];
    all.extend_from_slice(vars);
    Serve::start_with(env, Some(log), &all)
}

/// Stop the daemon and answer how long that took.
fn stop(serve: &mut Serve) -> Duration {
    let begin = Instant::now();
    serve.terminate();
    assert_eq!(serve.wait_exit(PATIENCE), Some(0), "{}", serve.log());
    begin.elapsed()
}

fn wait_until(what: &str, serve: &Serve, done: impl Fn() -> bool) {
    let begin = Instant::now();
    while !done() {
        assert!(begin.elapsed() < PATIENCE, "never {what}:\n{}", serve.log());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_daemon_sends_its_metrics() {
    let env = Env::new("mxsend");
    let receiver = Receiver::start(Behaviour::Take);
    let mut serve = serve(
        &env,
        "info",
        &[ON, (ENDPOINT, &receiver.url()), (INTERVAL, "500")],
    );
    wait_until("sent the number", &serve, || {
        !receiver.points(SAMPLED).is_empty()
    });
    let point = receiver.points(SAMPLED).remove(0);
    assert_eq!(point.value, 7.0);
    assert_eq!(point.tags, [("access".into(), "web".into())].into());

    let resource = receiver.resource();
    let named = |name: &str| resource.get(name).map(String::as_str);
    let id = std::fs::read_to_string(env.state_dir().join("instance-id")).unwrap();
    assert_eq!(named("service.name"), Some("crystalline"));
    assert_eq!(named("service.version"), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(named("service.instance.id"), Some(id.trim()));
    assert_eq!(named("host.name"), None, "{resource:?}");

    serve.wait_ready();
    stop(&mut serve);
}

/// The daemon knows the agents of the loops from its start, before one asks
/// for anything: a runner that never came back is what the alarm is for.
#[test]
fn an_agent_that_never_asks_is_told_from_the_start() {
    const LAST_SEEN: &str = "crystalline.loop.runner.last_seen";
    let env = Env::new("mxagent").with_var("CRYSTALLINE_AUTH_MCP", "true");
    let (ok, out, err) = env.run_full(&["agents", "add", "nightly", "--loops", "evolve"]);
    assert!(ok, "{out}{err}");
    let receiver = Receiver::start(Behaviour::Take);
    let mut serve = serve(
        &env,
        "info",
        &[ON, (ENDPOINT, &receiver.url()), (INTERVAL, "500")],
    );
    wait_until("told the runner", &serve, || {
        !receiver.points(LAST_SEEN).is_empty()
    });
    for point in receiver.points(LAST_SEEN) {
        assert_eq!(point.tags, [("loop".into(), "evolve".into())].into());
    }
    serve.wait_ready();
    stop(&mut serve);
}

/// How many people there are is sent only with the option for it. The
/// accounts are read at the start, before anybody came.
#[test]
fn the_people_are_counted_only_when_asked_for() {
    const ACCOUNTS: &str = "crystalline.users.accounts";
    const ACTIVE: &str = "crystalline.users.active";
    const FREQUENCY: &str = "crystalline.users.frequency";
    for usage in ["true", "false"] {
        let env = Env::new("mxusage");
        let (ok, out, err) = env.run_full(&["users", "add", "carol", "--mcp-token", "agent"]);
        assert!(ok, "{out}{err}");
        let receiver = Receiver::start(Behaviour::Take);
        let mut serve = serve(
            &env,
            "debug",
            &[
                ON,
                ("CRYSTALLINE_METRICS_USAGE", usage),
                (ENDPOINT, &receiver.url()),
                (INTERVAL, "500"),
            ],
        );
        serve.wait_ready();
        if usage == "true" {
            wait_until("counted the accounts", &serve, || {
                [ACCOUNTS, ACTIVE, FREQUENCY]
                    .iter()
                    .all(|metric| !receiver.points(metric).is_empty())
            });
            assert_eq!(receiver.points(ACCOUNTS)[0].value, 1.0);
            let told: BTreeMap<String, f64> = receiver
                .points(ACTIVE)
                .into_iter()
                .inspect(|point| assert_eq!(point.tags["access"], "any"))
                .map(|point| (point.tags["period"].clone(), point.value))
                .collect();
            let nobody = ["1h", "1d", "7d", "30d"].map(|period| (period.to_string(), 0.0));
            assert_eq!(told, nobody.into());
            let told: BTreeMap<String, f64> = receiver
                .points(FREQUENCY)
                .into_iter()
                .map(|point| (point.tags["days"].clone(), point.value))
                .collect();
            let nobody = ["1", "2-4", "5-11", "12-30"].map(|days| (days.to_string(), 0.0));
            assert_eq!(told, nobody.into());
        } else {
            let before = receiver.requests();
            wait_until("sent twice more", &serve, || {
                receiver.requests() > before + 1
            });
            assert!(receiver.points(ACCOUNTS).is_empty());
            assert!(receiver.points(ACTIVE).is_empty());
            assert!(receiver.points(FREQUENCY).is_empty());
        }
        stop(&mut serve);
    }
}

#[test]
fn an_inherited_endpoint_alone_sends_nothing() {
    let env = Env::new("mxoff");
    let receiver = Receiver::start(Behaviour::Take);
    let mut serve = serve(
        &env,
        "info",
        &[(ENDPOINT, &receiver.url()), (INTERVAL, "500")],
    );
    serve.wait_ready();
    // Several intervals.
    std::thread::sleep(Duration::from_secs(2));
    stop(&mut serve);
    assert_eq!(receiver.requests(), 0);
    assert_eq!(receiver.raw(), b"");
    let log = serve.log();
    assert!(log.contains("metrics off"), "{log}");
    assert!(!log.contains("sending the last metrics"), "{log}");
}

/// How long a new daemon needs to be ready, and then to stop, and what it
/// logged. `busy` waits for the moment to stop it.
fn start_and_stop(vars: &[(&str, &str)], busy: impl Fn(&Serve)) -> ([Duration; 2], String) {
    let env = Env::new("mxbad");
    let begin = Instant::now();
    let mut serve = serve(&env, "info", vars);
    serve.wait_ready();
    let ready = begin.elapsed();
    busy(&serve);
    let stopped = stop(&mut serve);
    ([ready, stopped], serve.log())
}

/// The stop waits at most 2 seconds for the receiver, the start not at all.
/// Each time is compared with a daemon without metrics on the same machine.
/// Other work on the machine can only add time, so the best of three tries
/// counts: a daemon that really waits is late in all of them.
///
/// A receiver that does not answer in the 2 seconds does not get the last
/// numbers, and the log says so. One that refuses may have done so in time.
#[test]
fn a_bad_receiver_does_not_hold_the_start_or_the_stop() {
    const MORE: Duration = Duration::from_secs(3);
    for behaviour in [
        Behaviour::Refuse,
        Behaviour::Hang,
        Behaviour::Slow(Duration::from_secs(5)),
    ] {
        let mut best = [Duration::MAX; 2];
        for _ in 0..3 {
            let (without, _) = start_and_stop(&[], |_| {});
            let receiver = Receiver::start(behaviour);
            let vars = [ON, (ENDPOINT, &receiver.url()), (INTERVAL, "500")];
            let (with, log) = start_and_stop(&vars, |serve| {
                // A sending is under way, or was given up.
                wait_until("tried to send", serve, || match behaviour {
                    Behaviour::Refuse => serve.log().contains("metrics could not be sent"),
                    _ => receiver.requests() > 0,
                });
            });
            let lost: Vec<&str> = log.lines().filter(|line| line.contains(LOST)).collect();
            if !matches!(behaviour, Behaviour::Refuse) {
                assert_eq!(lost.len(), 1, "{behaviour:?}: {log}");
            }
            assert!(!lost.concat().contains("127.0.0.1"), "{lost:?}");
            eprintln!("{behaviour:?}: [start, stop] {with:?}, without metrics {without:?}");
            for (best, (with, without)) in best.iter_mut().zip(with.into_iter().zip(without)) {
                *best = (*best).min(with.saturating_sub(without));
            }
            if best.iter().all(|more| *more <= MORE) {
                break;
            }
        }
        let [start, stop] = best;
        assert!(
            start <= MORE,
            "{behaviour:?}: the start took {start:?} more"
        );
        assert!(stop <= MORE, "{behaviour:?}: the stop took {stop:?} more");
    }
}

/// On a busy machine the 2 seconds of the stop can be too short even for a
/// receiver that works. The daemon says so then, and gets a second try.
#[test]
fn the_last_numbers_are_sent_at_stop() {
    for last_try in [false, true] {
        let env = Env::new("mxlast");
        let receiver = Receiver::start(Behaviour::Take);
        let mut serve = serve(
            &env,
            "info",
            &[ON, (ENDPOINT, &receiver.url()), (INTERVAL, "60000")],
        );
        serve.wait_ready();
        assert_eq!(receiver.requests(), 0, "nothing is sent before the stop");
        stop(&mut serve);
        let log = serve.log();
        if log.contains(LOST) && !last_try {
            continue;
        }
        assert!(!log.contains(LOST), "{log}");
        assert_eq!(receiver.requests(), 1, "{log}");
        let sent: Vec<f64> = receiver.points(SAMPLED).iter().map(|p| p.value).collect();
        assert_eq!(sent, [7.0]);
        return;
    }
}

/// The HTTP client logs the address it connects to, and could sign in with
/// the user and the password of the address. The path of the address and the
/// headers do reach the receiver, but are not logged either.
#[test]
fn a_password_in_the_address_is_neither_logged_nor_sent() {
    let env = Env::new("mxpw");
    let receiver = Receiver::start(Behaviour::Take);
    let address = receiver.url().replace("//", "//kb-agent:hunter2@") + "/tenant-7";
    let mut serve = serve(
        &env,
        "trace",
        &[
            ON,
            (ENDPOINT, &address),
            (HEADERS, "x-key=open-sesame"),
            (INTERVAL, "500"),
        ],
    );
    // Twice, so a connection that is used again is covered too.
    wait_until("sent twice", &serve, || receiver.requests() > 1);
    serve.wait_ready();
    stop(&mut serve);

    let log = serve.log();
    assert!(log.contains("metrics on"), "{log}");
    assert!(log.contains("hyper_util"), "the client's own lines: {log}");
    let sent = receiver.raw();
    assert!(!receiver.points(SAMPLED).is_empty());
    let in_log = |secret: &str| -> Vec<&str> {
        let lines = log.lines();
        lines.filter(|line| line.contains(secret)).collect()
    };
    let was_sent = |text: &str| {
        let text = text.as_bytes();
        sent.windows(text.len()).any(|part| part == text)
    };
    let base64 = base64::engine::general_purpose::STANDARD;
    for secret in [
        "kb-agent".to_string(),
        "hunter2".to_string(),
        base64.encode("kb-agent:hunter2"),
        base64.encode("hunter2"),
    ] {
        let lines = in_log(&secret);
        assert!(lines.is_empty(), "{secret} in the log: {lines:#?}");
        assert!(!was_sent(&secret), "{secret} was sent");
    }
    for private in ["tenant-7", "open-sesame"] {
        let lines = in_log(private);
        assert!(lines.is_empty(), "{private} in the log: {lines:#?}");
        assert!(was_sent(private), "{private} did not reach the receiver");
    }
}

/// The metrics [`Day::live`] cannot make a daemon send, each with its reason.
/// A new metric is either sent there or gets a line here.
const NOT_REACHED: &[(&str, &str)] = &[(
    "db.client.connection.timeouts",
    "only Postgres has a limit for the wait, and it is over only when every connection is taken",
)];

/// A day in `env` with the names of the domains sent or not, and everything
/// that must hold for what was sent: there is a point for every metric, with
/// its own tags only, and none of the names is in it.
fn a_day_names_nobody(env: Env, domains: bool) -> (Env, Day) {
    let wanted = if domains { "true" } else { "false" };
    let (env, mut day) = Day::begin(
        env,
        Receiver::start(Behaviour::Take),
        &[("CRYSTALLINE_METRICS_DOMAINS", wanted)],
    );
    day.live();
    for spec in SPECS {
        if NOT_REACHED.iter().any(|(name, _)| *name == spec.name) {
            let sent = day.receiver.points(spec.name);
            assert!(sent.is_empty(), "{} is reached: {sent:?}", spec.name);
        } else {
            day.wait_until_sent(spec.name);
        }
    }
    wait_until("told the program", &day.serve, || {
        let actions = day.receiver.points("crystalline.users.actions");
        actions.iter().any(|point| point.tags["access"] == PROGRAM)
    });
    stop(&mut day.serve);

    for name in day.receiver.names() {
        let spec = SPECS.iter().find(|spec| spec.name == name);
        let spec = spec.unwrap_or_else(|| panic!("{name} is not in the table"));
        for point in day.receiver.points(&name) {
            for tag in point.tags.keys() {
                let known = spec.tags.contains(&tag.as_str()) && (domains || tag != "domain");
                assert!(known, "{name} has the tag {tag}");
            }
        }
    }
    let resource: Vec<String> = day.receiver.resource().into_keys().collect();
    let own = ["service.instance.id", "service.name", "service.version"];
    let library = |name: &String| name.starts_with("telemetry.sdk.");
    let ours: Vec<&String> = resource.iter().filter(|name| !library(name)).collect();
    assert_eq!(ours, own);

    assert_eq!(day.sent_of(PRIVATE), [""; 0], "sent, and names somebody");
    (env, day)
}

/// The accounts, the engrams, the searches, the runs and GitHub all have
/// names, and a metric has none of them.
#[test]
fn nothing_received_names_anybody() {
    let (_env, day) = a_day_names_nobody(Env::new("mxday"), false);
    assert_eq!(day.sent_of(&[DOMAIN]), [""; 0]);
}

#[test]
fn the_domain_name_is_sent_only_when_asked() {
    let (_env, day) = a_day_names_nobody(Env::new("mxdom"), true);
    for spec in SPECS.iter().filter(|spec| spec.tags.contains(&"domain")) {
        let points = day.receiver.points(spec.name);
        let named = points
            .iter()
            .filter_map(|point| point.tags.get("domain"))
            .any(|domain| domain == DOMAIN);
        assert!(named, "{} does not name the domain: {points:?}", spec.name);
    }
}

/// The same with the index and the accounts in Postgres. Skipped without
/// `CRYSTALLINE_TEST_POSTGRES_URL`.
#[test]
fn a_daemon_on_postgres_sends_its_metrics() {
    let Some(pg) = PgScratch::new("mxpg") else {
        return;
    };
    let (_env, day) = a_day_names_nobody(Env::new("mxpg").on_postgres(&pg), false);
    assert_eq!(day.sent_of(&[DOMAIN]), [""; 0]);
    for metric in [
        "db.client.connection.wait_time",
        "db.client.connection.use_time",
        "db.client.connection.count",
    ] {
        let points = day.receiver.points(metric);
        for pool in ["read", "write"] {
            let sent = points.iter().any(|point| {
                point.tags["db.client.connection.pool.name"] == pool
                    && point.tags["db.system.name"] == "postgresql"
            });
            assert!(sent, "{metric} of the {pool} pool: {points:?}");
        }
    }
}

/// A sending to a receiver that never answers hangs for two minutes here. A
/// request that waited for it would take as long.
#[test]
fn a_request_keeps_its_time_while_the_receiver_hangs() {
    const LONGEST: Duration = Duration::from_secs(60);
    let (_env, day) = Day::begin(
        Env::new("mxhang"),
        Receiver::start(Behaviour::Hang),
        &[("OTEL_EXPORTER_OTLP_TIMEOUT", "120000")],
    );
    wait_until("tried to send", &day.serve, || day.receiver.requests() > 0);
    let begin = Instant::now();
    let written = day.write_engram(PROGRAM);
    assert_eq!(written["result"]["isError"], false, "{written}");
    let found = day.search_over_mcp(PROGRAM);
    assert_eq!(found["result"]["isError"], false, "{found}");
    let needed = begin.elapsed();
    assert!(needed < LONGEST, "a write and a search took {needed:?}");
    assert_eq!(day.receiver.requests(), 1, "the first sending still hangs");
}

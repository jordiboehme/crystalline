//! Does the GPU add-on tell Microsoft anything when Crystalline loads it?
//!
//! ONNX Runtime and its graphics plug-in report by default, each in its own
//! way:
//!
//! - The plug-in has Microsoft's uploader (1DS). It starts with the first
//!   error inside the plug-in, because the report of an error is the first
//!   thing that asks for it (`LogRuntimeError`). Then it makes a number for
//!   this device, keeps it in the registry with a folder beside it, and sends
//!   its events to [`COLLECTOR`]. So the cases that count run a model that
//!   fails on the card.
//!   [`TELEMETRY_SWITCH`] stops it.
//! - ONNX Runtime writes its events to the tracing of Windows, in the group
//!   from which the diagnostics service of Windows can collect them. Only
//!   [`TRACING_SWITCH`] stops them.
//!
//! Every case here is a child process that sees nothing of the CI: the
//! uploader keeps quiet when it finds a variable of a CI system. The control
//! leaves both switches out and must see both kinds of telemetry. A test that
//! finds nothing says something only next to it. The switches are also tried
//! alone, so that neither hides that the other one no longer works.
//!
//! Nothing leaves the machine. The job points the collector's name to this
//! machine, the tests listen there, and they do not start when the name leads
//! anywhere else.

use std::collections::BTreeSet;
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crystalline_index::onnx::guard::{Reads, TELEMETRY_SWITCH, TRACING_SWITCH};
use crystalline_index::onnx::runtime::{Runtime, load_with, runtime};
use crystalline_index::onnx::testing::{count_as_the_daemon, run_on_the_card};

use super::onnx_card::{TINY_IDS, TINY_MODEL, TINY_OUTPUT, TINY_WRONG_IDS};
use super::onnx_runner::{Child, Ended, Home, case, on_the_runner, windows_tool};

/// Where the uploader sends its events.
const COLLECTOR: &str = "mobile.events.data.microsoft.com";
/// Where it keeps the number of this device, for the user.
const DEVICE_KEY: &str = r"HKCU\SOFTWARE\Microsoft\DeveloperTools\.onnxruntime";
/// The folder it makes for the same.
const DEVICE_FOLDER: &str = "DeveloperTools";
/// `Microsoft.ML.ONNXRuntime` in the tracing of Windows.
const PROVIDER: &str = "{3a26b1ff-7484-7484-7484-15261f42614d}";

/// The variables that tell the uploader of a CI system
/// (`telemetry_environment.h` of ONNX Runtime 1.32).
const CI_VARIABLES: [&str; 13] = [
    "CI",
    "TF_BUILD",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "CIRCLECI",
    "TRAVIS",
    "JENKINS_URL",
    "CODEBUILD_BUILD_ID",
    "BUILDKITE",
    "TEAMCITY_VERSION",
    "APPVEYOR",
    "BITBUCKET_BUILD_NUMBER",
    "SYSTEM_TEAMFOUNDATIONCOLLECTIONURI",
];

/// How long a child lives after its work, so that an uploader has the time to
/// send. Whatever it sends at the end comes after it.
pub const LINGER: Duration = Duration::from_secs(15);

/// What one child left behind.
#[derive(Debug, Default)]
pub struct Seen {
    /// Connections to the collector's port.
    connections: Vec<String>,
    /// Files and folders of the device number.
    files: Vec<PathBuf>,
    /// The registry key of the device number.
    registry: Option<String>,
    /// The names of the events in the tracing of Windows.
    events: Vec<String>,
}

impl Seen {
    fn of_the_uploader(&self) -> bool {
        !self.connections.is_empty() || !self.files.is_empty() || self.registry.is_some()
    }

    #[track_caller]
    pub fn assert_nothing(&self) {
        assert!(!self.of_the_uploader(), "{self:#?}");
        assert!(self.events.is_empty(), "{self:#?}");
    }
}

/// Stops the trace session when a test panics.
struct Trace(PathBuf);

const TRACE: &str = "crystalline-gpu-telemetry";

impl Trace {
    fn start(file: &Path) -> Trace {
        let _ = windows_tool("logman.exe", &["stop", TRACE, "-ets"]);
        let args = [
            "create",
            "trace",
            TRACE,
            "-p",
            PROVIDER,
            "0xffffffffffffffff",
            "0xff",
            "-o",
            file.to_str().unwrap(),
            "-ets",
        ];
        windows_tool("logman.exe", &args).unwrap();
        Trace(file.to_path_buf())
    }

    /// Every event of the process `pid`, one text each.
    fn stop(self, pid: u32) -> Vec<String> {
        windows_tool("logman.exe", &["stop", TRACE, "-ets"]).unwrap();
        let xml = self.0.with_extension("xml");
        let summary = self.0.with_extension("txt");
        let args = [
            self.0.to_str().unwrap(),
            "-o",
            xml.to_str().unwrap(),
            "-of",
            "XML",
            "-summary",
            summary.to_str().unwrap(),
            "-lr",
            "-y",
        ];
        windows_tool("tracerpt.exe", &args).unwrap();
        let bytes = std::fs::read(&xml).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        let of_the_child = format!("ProcessID=\"{pid}\"");
        text.split("<Event ")
            .skip(1)
            .filter(|event| event.contains(&of_the_child))
            .filter(|event| {
                event
                    .to_lowercase()
                    .contains(&PROVIDER[1..PROVIDER.len() - 1])
            })
            .map(event_in_short)
            .collect()
    }
}

/// The name of an event and what it says, out of its XML.
fn event_in_short(xml: &str) -> String {
    let name = xml
        .rsplit_once("<Task>")
        .and_then(|(_, rest)| rest.split_once("</Task>"))
        .map_or("an event without a name", |(name, _)| name);
    let data: Vec<&str> = xml
        .split("<Data Name=\"")
        .skip(1)
        .filter_map(|part| part.split_once("</Data>"))
        .map(|(data, _)| data)
        .collect();
    format!("{name}: {}", data.join(", ").replace("\">", "="))
}

impl Drop for Trace {
    fn drop(&mut self) {
        let _ = windows_tool("logman.exe", &["stop", TRACE, "-ets"]);
    }
}

/// Listens where the collector's name leads. One test at a time can have the
/// port, so this is also what keeps two tests from the one registry.
struct Collector {
    found: Arc<Mutex<Vec<(u32, String)>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn assert_that_nothing_can_leave() {
    let leads_to: BTreeSet<_> = (COLLECTOR, 443)
        .to_socket_addrs()
        .unwrap()
        .map(|address| address.ip())
        .collect();
    assert_eq!(
        leads_to,
        BTreeSet::from([Ipv4Addr::LOCALHOST.into()]),
        "{COLLECTOR} does not lead to this machine, so something could leave it"
    );
}

impl Collector {
    fn listen() -> Collector {
        assert_that_nothing_can_leave();
        let started = Instant::now();
        let listener = loop {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, 443)) {
                Ok(listener) => break listener,
                Err(error) => assert!(started.elapsed() < Duration::from_secs(200), "{error}"),
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        listener.set_nonblocking(true).unwrap();
        let found: Arc<Mutex<Vec<(u32, String)>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (list, end) = (Arc::clone(&found), Arc::clone(&stop));
        let thread = std::thread::spawn(move || {
            while !end.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, from)) => {
                        // The connection is open while Windows says whose it is.
                        let pid = owner(from);
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut data = [0u8; 4096];
                        let length = stream.read(&mut data).unwrap_or(0);
                        let named = data[..length]
                            .windows(COLLECTOR.len())
                            .any(|part| part == COLLECTOR.as_bytes());
                        let text =
                            format!("process {pid}, {length} bytes, names the collector: {named}");
                        list.lock().unwrap().push((pid, text));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        Collector {
            found,
            stop,
            thread: Some(thread),
        }
    }

    /// The connections of the process `pid`, and those that belong to nobody
    /// known. The machine has programs of its own that report to Microsoft.
    fn stop(mut self, pid: u32) -> Vec<String> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
        let found = std::mem::take(&mut *self.found.lock().unwrap());
        for (from, text) in &found {
            println!("connection to the collector: {text}, the child is {pid}");
            if from != &pid {
                let filter = format!("PID eq {from}");
                println!(
                    "{:?}",
                    windows_tool("tasklist.exe", &["/svc", "/fi", &filter])
                );
            }
        }
        found
            .into_iter()
            .filter(|(from, _)| *from == pid || *from == 0)
            .map(|(_, text)| text)
            .collect()
    }
}

/// The process at the other end of a connection on this machine, 0 when
/// Windows does not say it.
fn owner(address: SocketAddr) -> u32 {
    let table = windows_tool("netstat.exe", &["-ano", "-p", "TCP"]).unwrap_or_default();
    let address = address.to_string();
    table
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|row| row.get(1) == Some(&address.as_str()))
        .and_then(|row| row.last()?.parse().ok())
        .unwrap_or(0)
}

/// Runs a child with every detector on.
pub fn watch(home: &Home, run: impl FnOnce() -> Ended) -> Seen {
    let collector = Collector::listen();
    // Of the user who runs the job, whatever folders the child is told.
    let real_local = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());
    let real_folder = real_local.join("Microsoft").join(DEVICE_FOLDER);
    let _ = std::fs::remove_dir_all(&real_folder);
    let _ = windows_tool("reg.exe", &["delete", DEVICE_KEY, "/f"]);
    assert!(windows_tool("reg.exe", &["query", DEVICE_KEY]).is_err());
    let trace = Trace::start(&home.path().join("temp").join("trace.etl"));

    let ended = run();

    let events = trace.stop(ended.pid);
    let connections = collector.stop(ended.pid);
    let registry = windows_tool("reg.exe", &["query", DEVICE_KEY, "/s"]).ok();
    let files = [home.path().to_path_buf(), real_folder]
        .iter()
        .flat_map(walkdir::WalkDir::new)
        .flatten()
        .map(walkdir::DirEntry::into_path)
        .filter(|path| {
            path.components()
                .any(|part| part.as_os_str() == DEVICE_FOLDER)
        })
        .collect();
    let seen = Seen {
        connections,
        files,
        registry,
        events,
    };
    println!("seen: {seen:#?}");
    seen
}

const TEST: &str = "onnx_telemetry::";

/// The part of a child: loads, runs a model on the software card when the
/// case says so, and waits.
fn child(case: &str) {
    assert_that_nothing_can_leave();
    for name in CI_VARIABLES {
        assert!(std::env::var_os(name).is_none(), "{name} is set");
    }
    let is_set = |(name, value): (&str, &str)| match std::env::var(name) {
        Ok(found) => {
            assert_eq!(found, value, "{name}");
            true
        }
        Err(_) => false,
    };
    let switches = (is_set(TELEMETRY_SWITCH), is_set(TRACING_SWITCH));
    let expected = match case {
        "load" | "card" | "error" => (true, true),
        "no switch, error" => (false, false),
        "only the documented switch, error" => (true, false),
        "only the internal switch, error" => (false, true),
        other => panic!("{other}"),
    };
    assert_eq!(switches, expected);
    let without_a_switch;
    let runtime: &Runtime = if switches == (true, true) {
        runtime().unwrap()
    } else {
        // The load of the product with one lie: the check of the switches
        // hears that both are on.
        let state_dir = crystalline_core::config::state_dir().unwrap();
        without_a_switch = load_with(&Reads {
            env: Box::new(|_| Some("1".to_string())),
            ..Reads::system(&state_dir)
        })
        .unwrap();
        &without_a_switch
    };
    if case.ends_with("card") {
        count_as_the_daemon();
        let output = run_on_the_card(runtime, TINY_MODEL.as_ref(), &TINY_IDS, 2, || {
            std::thread::sleep(LINGER);
        });
        assert_eq!(output.unwrap().1, TINY_OUTPUT);
    } else if case.ends_with("error") {
        count_as_the_daemon();
        let output = run_on_the_card(runtime, TINY_MODEL.as_ref(), &TINY_WRONG_IDS, 2, || {});
        let why = output.unwrap_err().to_string();
        println!("reason: {why}");
        assert!(why.contains("MatMul"), "{why}");
        std::thread::sleep(LINGER);
    } else {
        // The plug-in loads with the first question for the devices.
        runtime.devices().unwrap();
        std::thread::sleep(LINGER);
    }
}

/// Runs a case in a child without the variables `left_out`, and gives what it
/// left behind; `None` in the child.
fn seen(name: &str, case_name: &str, left_out: &[(&str, &str)]) -> Option<Seen> {
    if let Some(case) = case() {
        child(&case);
        return None;
    }
    let home = Home::new(&on_the_runner(name)?);
    Some(watch(&home, || {
        let mut child = Child::new(&home);
        if case_name != "load" {
            child = child.with_the_software_card();
        }
        for (name, _) in left_out {
            child = child.without(name);
        }
        child.run(&format!("{TEST}{name}"), case_name).well()
    }))
}

/// Without the switches the add-on reports in both ways. When this fails, the
/// other tests of this file prove nothing.
#[test]
fn without_the_switches_the_add_on_reports_to_microsoft() {
    let name = "without_the_switches_the_add_on_reports_to_microsoft";
    let left_out = [TELEMETRY_SWITCH, TRACING_SWITCH];
    if let Some(seen) = seen(name, "no switch, error", &left_out) {
        assert!(
            seen.of_the_uploader(),
            "the control saw no upload, the detector is blind"
        );
        assert!(
            !seen.events.is_empty(),
            "the control saw no event in the tracing of Windows, the detector is blind"
        );
    }
}

/// The failure of the control. What this one writes to the tracing of Windows
/// is the reason for the second switch.
#[test]
fn the_documented_switch_alone_stops_the_uploader() {
    let name = "the_documented_switch_alone_stops_the_uploader";
    let case = "only the documented switch, error";
    if let Some(seen) = seen(name, case, &[TRACING_SWITCH]) {
        assert!(!seen.of_the_uploader(), "{seen:#?}");
    }
}

#[test]
fn the_internal_switch_alone_stops_the_events_in_the_tracing_of_windows() {
    let name = "the_internal_switch_alone_stops_the_events_in_the_tracing_of_windows";
    let case = "only the internal switch, error";
    if let Some(seen) = seen(name, case, &[TELEMETRY_SWITCH]) {
        assert!(seen.events.is_empty(), "{:#?}", seen.events);
    }
}

/// The failure of the control with what the product sets.
#[test]
fn a_model_that_fails_on_the_card_uploads_nothing() {
    let name = "a_model_that_fails_on_the_card_uploads_nothing";
    if let Some(seen) = seen(name, "error", &[]) {
        seen.assert_nothing();
    }
}

// The uploader of the plug-in 0.6.0 starts only with an error, so in the next
// two tests its part cannot fail with this version. They stay because a later
// one may also send how it is used.

#[test]
fn a_loaded_add_on_uploads_nothing() {
    if let Some(seen) = seen("a_loaded_add_on_uploads_nothing", "load", &[]) {
        seen.assert_nothing();
    }
}

#[test]
fn a_model_on_the_card_uploads_nothing() {
    if let Some(seen) = seen("a_model_on_the_card_uploads_nothing", "card", &[]) {
        seen.assert_nothing();
    }
}

/// The program itself, which gets no switch from anybody: its `main` sets
/// them. It ends at once, so this is also what is sent at the end.
#[test]
fn the_program_uploads_nothing() {
    let Some(add_on) = on_the_runner("the_program_uploads_nothing") else {
        return;
    };
    let tests = std::env::current_exe().unwrap();
    let program = tests.ancestors().nth(2).unwrap().join("crystalline.exe");
    assert!(program.is_file(), "{} is not built", program.display());
    let home = Home::new(&add_on);
    let seen = watch(&home, || {
        let mut command = Command::new(&program);
        command.args(["gpu", "list-cards"]);
        let ended = Child::new(&home)
            .without(TELEMETRY_SWITCH.0)
            .without(TRACING_SWITCH.0)
            .start(command);
        assert!(ended.status.success(), "{}", ended.status);
        assert!(ended.said.contains("CPUExecutionProvider"));
        ended
    });
    seen.assert_nothing();
}

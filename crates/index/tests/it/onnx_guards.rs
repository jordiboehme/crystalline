//! Rules about the source of the GPU add-on's code that no type can hold.

use std::path::{Path, PathBuf};

const RUNTIME: &str = "crates/index/src/onnx/runtime.rs";
const SESSION: &str = "crates/index/src/onnx/session.rs";

/// Every Rust file of the workspace's crates: its path with `/` and its code
/// without the lines that are only a comment.
fn sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for entry in walkdir::WalkDir::new(root.join("crates")) {
        let entry = entry.unwrap();
        if entry.path().extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let path: PathBuf = entry.path().strip_prefix(&root).unwrap().into();
        let code = std::fs::read_to_string(entry.path())
            .unwrap()
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        found.push((path.to_string_lossy().replace('\\', "/"), code));
    }
    assert!(found.len() > 100, "found only {} files", found.len());
    found
}

/// How often `word` stands in `code` and is not the end of a longer name.
fn count(code: &str, word: &str) -> usize {
    code.match_indices(word)
        .filter(|(at, _)| !code[..*at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
        .count()
}

#[test]
fn onnx_runtime_is_loaded_in_one_place() {
    // Put together here, so that this file does not name them.
    let library = ["ort", "::"].concat();
    let load = [&library, "init_from"].concat();
    let load_by_name = [&library, "init("].concat();
    let mut loads = Vec::new();
    for (path, code) in sources() {
        if count(&code, &library) > 0 {
            assert!(
                path.starts_with("crates/index/src/onnx/"),
                "{path} calls ONNX Runtime"
            );
        }
        // Without a path the library comes from wherever Windows finds one.
        assert_eq!(count(&code, &load_by_name), 0, "{path}");
        for _ in 0..count(&code, &load) {
            loads.push(path.clone());
        }
        assert!(
            !code.contains("init_from") || path == RUNTIME || path.ends_with("onnx_guards.rs"),
            "{path} names the function that loads ONNX Runtime"
        );
    }
    assert_eq!(loads, [RUNTIME]);
}

/// A session that names no device lets the library pick one, so there is one
/// way to make a session, and it cannot leave the device out.
#[test]
fn an_onnx_session_is_made_in_one_place_and_names_its_device() {
    let builders = [
        ["Session", "::builder"].concat(),
        ["Session", "Builder"].concat(),
    ];
    let mut made = Vec::new();
    for (path, code) in sources() {
        for word in &builders {
            for _ in 0..count(&code, word) {
                made.push(path.clone());
            }
        }
        if path == SESSION {
            assert_eq!(count(&code, "with_devices("), 1);
            assert_eq!(code.matches(".commit_from").count(), 1);
        }
    }
    assert_eq!(made, [SESSION]);
}

#[test]
fn unsafe_code_of_the_add_on_is_in_two_files() {
    let mut with_unsafe: Vec<String> = sources()
        .into_iter()
        .filter(|(path, code)| {
            path.starts_with("crates/index/src/onnx/") && count(code, "unsafe") > 0
        })
        .map(|(path, _)| path)
        .collect();
    with_unsafe.sort();
    assert_eq!(
        with_unsafe,
        [
            "crates/index/src/onnx/meta.rs",
            "crates/index/src/onnx/win.rs"
        ]
    );
}

/// The note about bad ends holds for one process, so no command may use the
/// graphics card: somebody can stop it with Ctrl-C.
#[test]
fn only_the_daemon_may_use_the_graphics_card() {
    const DAEMON: &str = "crates/service/src/daemon.rs";
    let word = ["allow_card", "()"].concat();
    let mut callers = Vec::new();
    for (path, code) in sources() {
        let code = code.replace(&["pub fn ", &word].concat(), "");
        for _ in 0..count(&code, &word) {
            callers.push(path.clone());
        }
    }
    assert_eq!(callers, [DAEMON]);
    // Before the first model.
    assert_order(
        DAEMON,
        "pub async fn run_serve(",
        &["onnx::allow_card", "= CardLeaver", "build_provider("],
    );
    // Before anything that ends a tick early.
    assert_order(
        DAEMON,
        "pub async fn run_embed_tick(",
        &["onnx::check_card_health()", "continue;"],
    );
}

/// Where each of `parts` stands first after `from` is in this order.
fn assert_order(path: &str, from: &str, parts: &[&str]) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let text = std::fs::read_to_string(root.join(path)).unwrap();
    let rest = text.split_once(from).expect(from).1;
    let first = |part: &&str| {
        rest.find(part)
            .unwrap_or_else(|| panic!("{path}: no {part}"))
    };
    let places: Vec<usize> = parts.iter().map(first).collect();
    assert!(places.is_sorted(), "{path}: {parts:?} stand at {places:?}");
}

/// Windows ends a process a few seconds after a sign-out, so the note about
/// the card is closed before anything that can take longer.
#[test]
fn every_stop_leaves_the_graphics_card_first() {
    const LEAVE: &str = "onnx::leave_card()";
    let daemon = "crates/service/src/daemon.rs";
    let stop = "    shared.trigger_shutdown(reason);\n";
    assert_order(daemon, stop, &[LEAVE, ".await"]);
    assert_order(daemon, "impl Drop for CardLeaver", &[LEAVE, "}\n}\n"]);
    let standby = "crates/service/src/standby.rs";
    assert_order(standby, "fn exit_fenced(", &[LEAVE, "exit_with("]);
    assert_order(standby, "async fn leave(", &[LEAVE, ".await"]);
}

/// Two gates would each let a model on the card, and each would count only
/// its own sessions.
#[test]
fn both_models_pass_the_same_gate() {
    for load in [
        "crates/index/src/embed/local.rs",
        "crates/index/src/nli/local.rs",
    ] {
        assert_order(
            load,
            "async fn build_on_blocking(",
            &["= onnx::load(", "gpu::CARD_GATE,", "= loaded?;"],
        );
        // A lost card takes its proof back at the gate.
        let told = match load.contains("nli") {
            true => "losing(|| { crate::onnx::gpu::CARD_GATE.lost(); })",
            false => "onnx::with_a_way_back( slot, &crate::onnx::gpu::CARD_GATE,",
        };
        let (_, code) = sources()
            .into_iter()
            .find(|(path, _)| path == load)
            .unwrap();
        let code = code.split("mod tests {").next().unwrap();
        assert_eq!(count(code, "Gate::new"), 0, "{load}");
        // The way that asks first whether this is the daemon.
        assert_eq!(count(code, "runtime::runtime("), 0, "{load}");
        let code = code.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(count(&code, told), 1, "{load}");
    }
}

/// The old add-on goes when a model runs through the new one, and never when
/// somebody only looks at the add-on, as `gpu status` does.
#[test]
fn older_add_ons_go_after_a_model_runs_through_the_new_one() {
    let word = ["remove_older_add_ons", "()"].concat();
    let mut callers = Vec::new();
    for (path, code) in sources() {
        let code = code.replace(&["pub(crate) fn ", &word].concat(), "");
        for _ in 0..count(&code, &word) {
            callers.push(path.clone());
        }
    }
    callers.sort();
    let loads = [
        "crates/index/src/embed/local.rs",
        "crates/index/src/nli/local.rs",
    ];
    assert_eq!(callers, loads);
    for load in loads {
        assert_order(
            load,
            "async fn build_on_blocking(",
            &["= loaded?;", "== Engine::OnnxRuntime", &word],
        );
    }
}

/// After an update the add-on on the disk can be the one for the version
/// before. The checks before a load then refuse it, and this is the device
/// line that comes of it.
#[test]
fn an_add_on_of_another_version_is_refused_with_the_line_for_status() {
    use crystalline_core::addon;
    use crystalline_index::device::DeviceReport;
    use crystalline_index::onnx::guard::{NotHeld, Reads, folder_to_load};

    let state = tempfile::tempdir().unwrap();
    let older = addon::addon_root(state.path()).join("ort1.0.0-webgpu0.1.0");
    std::fs::create_dir_all(&older).unwrap();
    std::fs::write(older.join("onnxruntime.dll"), "older").unwrap();
    let state_dir = state.path().to_path_buf();
    let reads = Reads {
        folder: addon::addon_dir(&state_dir),
        hold: Box::new(|_| {
            Err(NotHeld {
                file: "onnxruntime.dll",
                in_use: false,
            })
        }),
        pause: Box::new(|| {}),
        addon: Box::new(move || addon::inspect(&state_dir)),
        vc_file: Box::new(|_| unreachable!("the add-on is refused first")),
        env: Box::new(|_| unreachable!("the add-on is refused first")),
        fits_code_page: Box::new(|_| unreachable!("the add-on is refused first")),
        short_path: Box::new(|_| unreachable!("the add-on is refused first")),
        only_system_dlls: Box::new(|| unreachable!("the add-on is refused first")),
    };
    let report = DeviceReport {
        reason: Some(folder_to_load(&reads).unwrap_err()),
        ..DeviceReport::cpu()
    };
    assert_eq!(
        report.to_string(),
        "cpu (fallback: gpu add-on is for another version, run crystalline gpu install)"
    );
}

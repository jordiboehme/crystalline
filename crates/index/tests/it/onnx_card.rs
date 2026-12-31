//! The whole way of the GPU add-on on the software adapter of Windows, for a
//! machine without a graphics card. See `onnx_runner.rs` for where it runs.
//!
//! The adapter calculates on the processor, but everything else is real: the
//! plug-in, Direct3D 12, the shader compiler, the gate in front of a card and
//! the note about bad ends.

use std::path::Path;

use crystalline_core::addon::{addon_dir, read_marker};
use crystalline_index::CpuReason;
use crystalline_index::onnx::guard::{PLUGIN_DLL, Reads};
use crystalline_index::onnx::runtime::{Runtime, load_with, runtime};
use crystalline_index::onnx::testing::{
    SKIP_DEVELOPER_MODE_ENV, count_as_the_daemon, run_on_the_card,
};
use crystalline_index::onnx::win;

use super::onnx_runner::{Child, DeveloperModeKeys, Ended, Home, case, on_the_runner};

/// Three numbers for each row, times a 3 x 2 matrix. It takes the input of
/// our real models, `input_ids`, so it runs through the product's own session.
/// Made with onnx 1.24.0, after
/// `from onnx import helper as h, TensorProto as T, save`:
///
/// ```text
/// w = h.make_tensor("w", T.FLOAT, [3, 2], [1, 0, 0, 1, 1, 1])
/// g = h.make_graph([h.make_node("Cast", ["input_ids"], ["x"], to=T.FLOAT), h.make_node("MatMul", ["x", "w"], ["y"])], "tiny", [h.make_tensor_value_info("input_ids", T.INT64, [None, None])], [h.make_tensor_value_info("y", T.FLOAT, [None, None])], [w])
/// save(h.make_model(g, opset_imports=[h.make_opsetid("", 21)], ir_version=10), "tiny.onnx")
/// ```
pub const TINY_MODEL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tiny.onnx");
pub const TINY_IDS: [i64; 6] = [1, 2, 3, 4, 5, 6];
/// Rows of four numbers, which the matrix does not take. The session starts,
/// and the plug-in fails when it runs the model.
pub const TINY_WRONG_IDS: [i64; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
pub const TINY_OUTPUT: [f32; 4] = [4.0, 5.0, 10.0, 11.0];

const COMPILER_DLL: &str = "dxcompiler.dll";
const DXIL_DLL: &str = "dxil.dll";

/// Windows ends a process with this code when a program finds its own state
/// broken (`STATUS_STACK_BUFFER_OVERRUN`, also what a fail-fast gives).
const FAIL_FAST: u32 = 0xC000_0409;

/// Runs the tiny model on the card, as the daemon would.
fn tiny_on_the_card(runtime: &Runtime, then: impl FnOnce()) -> Result<(), String> {
    count_as_the_daemon();
    let (shape, numbers) = run_on_the_card(runtime, TINY_MODEL.as_ref(), &TINY_IDS, 2, then)
        .map_err(|reason| reason.to_string())?;
    assert_eq!((shape, numbers), (vec![2, 2], TINY_OUTPUT.to_vec()));
    Ok(())
}

/// The case of a child that says why the model did not get on the card. The
/// shader compiler is loaded with the first session, so without it there was
/// none.
fn say_the_reason() {
    let reason = tiny_on_the_card(runtime().unwrap(), || {}).unwrap_err();
    assert!(!win::is_loaded(COMPILER_DLL), "a session was made");
    println!("reason: {reason}");
}

#[track_caller]
fn assert_said(ended: &Ended, text: &str) {
    assert!(ended.said.contains(text), "no {text:?}");
}

fn full(name: &str) -> String {
    format!("onnx_card::{name}")
}

/// The numbers are right, our two options reach the plug-in, and the shader
/// compiler is the add-on's own, with no `dxil.dll` from the folder where the
/// program was started.
#[test]
fn the_tiny_model_runs_on_the_software_card_with_our_options() {
    let name = "the_tiny_model_runs_on_the_software_card_with_our_options";
    if case().is_some() {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .init();
        let state_dir = crystalline_core::config::state_dir().unwrap();
        // One that the compiler would take: another copy of itself.
        let compiler = addon_dir(&state_dir).join(COMPILER_DLL);
        std::fs::copy(&compiler, state_dir.join(DXIL_DLL)).unwrap();
        std::env::set_current_dir(&state_dir).unwrap();

        let runtime = runtime().unwrap();
        println!("{runtime:?}");
        tiny_on_the_card(runtime, || {
            let loaded = win::loaded_path(COMPILER_DLL).expect("the compiler is loaded");
            let same = |path: &Path| std::fs::canonicalize(path).unwrap();
            assert_eq!(same(&loaded), same(&compiler));
            if let Some(dxil) = win::loaded_path(DXIL_DLL) {
                let windows = std::env::var_os("SystemRoot").unwrap();
                assert!(same(&dxil).starts_with(same(windows.as_ref())), "{dxil:?}");
            }
        })
        .unwrap();
        return;
    }
    let Some(add_on) = on_the_runner(name) else {
        return;
    };
    let home = Home::new(&add_on);
    let ended = Child::new(&home)
        .with_the_software_card()
        .with("RUST_LOG", "ort=debug")
        .run(&full(name), "tiny")
        .well();
    // The numbers of Dawn: high performance, and Direct3D 12.
    assert_said(&ended, "WebGPU EP power preference: 2");
    assert_said(&ended, "WebGPU EP Dawn backend type: 4");
    // The model was let go, so this is no bad end.
    let note = read_marker(&home.state_dir()).unwrap();
    assert_eq!((note.open, note.bad_ends), (false, 0));
}

#[test]
fn without_any_card_the_model_stays_off_it() {
    let name = "without_any_card_the_model_stays_off_it";
    if case().is_some() {
        return say_the_reason();
    }
    let Some(add_on) = on_the_runner(name) else {
        return;
    };
    let home = Home::new(&add_on);
    let ended = Child::new(&home).run(&full(name), "no card").well();
    assert_said(
        &ended,
        "reason: no dedicated card: no graphics card was found",
    );
    assert_eq!(read_marker(&home.state_dir()), None);
}

/// The tiny model is too small to show which card holds it.
#[test]
fn a_card_that_nothing_proves_is_not_kept() {
    let name = "a_card_that_nothing_proves_is_not_kept";
    if case().is_some() {
        let reason = tiny_on_the_card(runtime().unwrap(), || {}).unwrap_err();
        return println!("reason: {reason}");
    }
    let Some(add_on) = on_the_runner(name) else {
        return;
    };
    let home = Home::new(&add_on);
    let ended = Child::new(&home)
        .with_the_software_card()
        .without("CRYSTALLINE_GPU_TRUST_PICK")
        .run(&full(name), "not proven")
        .well();
    assert_said(
        &ended,
        "reason: could not confirm which graphics card ran: ",
    );
}

#[test]
fn with_developer_mode_on_no_session_is_made() {
    let name = "with_developer_mode_on_no_session_is_made";
    match case().as_deref() {
        Some("on") => return say_the_reason(),
        Some(_) => return tiny_on_the_card(runtime().unwrap(), || {}).unwrap(),
        None => {}
    }
    let Some(add_on) = on_the_runner(name) else {
        return;
    };
    let home = Home::new(&add_on);
    let run = |case| {
        Child::new(&home)
            .with_the_software_card()
            .run(&full(name), case)
            .well()
    };
    {
        let _on = DeveloperModeKeys::set(1, None);
        assert_said(&run("on"), "reason: Windows Developer Mode is on");
        assert_eq!(read_marker(&home.state_dir()), None);
    }
    // The policy wins over the settings, for the plug-in as well: with the
    // mode on, this child would end like the ones of the next test.
    let _off = DeveloperModeKeys::set(1, Some(0));
    run("off by policy");
}

/// What the check of Developer Mode is there for. The plug-in ends the
/// process, the note stays open, and the third start leaves the card alone.
/// When the first child lives, the plug-in no longer does it.
#[test]
fn two_ends_in_the_plug_in_close_the_gate_for_the_third_start() {
    let name = "two_ends_in_the_plug_in_close_the_gate_for_the_third_start";
    match case().as_deref() {
        Some("ends") => return tiny_on_the_card(runtime().unwrap(), || {}).unwrap(),
        Some(_) => return say_the_reason(),
        None => {}
    }
    let Some(add_on) = on_the_runner(name) else {
        return;
    };
    let home = Home::new(&add_on);
    let run = |case| {
        Child::new(&home)
            .with_the_software_card()
            .with(SKIP_DEVELOPER_MODE_ENV, "1")
            .run(&full(name), case)
    };
    {
        let _on = DeveloperModeKeys::set(1, None);
        for earlier in [0, 1] {
            let ended = run("ends");
            assert_eq!(ended.status.code(), Some(FAIL_FAST.cast_signed()));
            let note = read_marker(&home.state_dir()).unwrap();
            assert_eq!((note.open, note.bad_ends), (true, earlier));
        }
    }
    // Developer Mode is off again, so nothing but the note is the reason.
    let third = run("third").well();
    assert_said(
        &third,
        "reason: Crystalline ended twice while it used the graphics card",
    );
}

/// A user's name can have letters that the code page of Windows lacks.
#[test]
fn an_add_on_folder_outside_the_code_page_works_through_its_short_path() {
    let name = "an_add_on_folder_outside_the_code_page_works_through_its_short_path";
    if let Some(case) = case() {
        let state_dir = crystalline_core::config::state_dir().unwrap();
        assert!(!win::fits_code_page(&state_dir), "{}", state_dir.display());
        let reads = Reads::system(&state_dir);
        if case == "short" {
            let runtime = load_with(&reads).unwrap();
            return tiny_on_the_card(&runtime, || {}).unwrap();
        }
        // The library takes any path, so only the card is out.
        let runtime = load_with(&Reads {
            short_path: Box::new(|_| None),
            ..reads
        })
        .unwrap();
        let Err(CpuReason::PlugIn(why)) = runtime.devices() else {
            panic!("{:?}", runtime.devices());
        };
        assert!(!win::is_loaded(PLUGIN_DLL));
        assert!(runtime.cpu_device().is_ok());
        let folder = addon_dir(&state_dir);
        assert!(why.contains(&folder.display().to_string()), "{why}");
        assert!(why.contains("cannot read"), "{why}");
        return;
    }
    let Some(add_on) = on_the_runner(name) else {
        return;
    };
    // The second one with a letter of an alphabet that no western code page
    // has at all.
    for folder in ["\u{141}\u{f3}d\u{17a}", "\u{6771}\u{4eac}"] {
        let home = Home::in_folder(&add_on, folder);
        for case in ["short", "no short path"] {
            Child::new(&home)
                .with_the_software_card()
                .run(&full(name), case)
                .well();
        }
    }
}

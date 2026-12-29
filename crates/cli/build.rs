//! Build script for the `crystalline` binary: the Windows linker settings.
//!
//! Windows gives a process's main thread a 1 MiB stack by default, where
//! Linux and macOS give 8 MiB. Unoptimized (debug profile) builds of this
//! crate allocate over 1 MiB of main-thread frame before doing anything at
//! all - debug codegen gives every temporary in the large clap command tree
//! and dispatch its own stack slot - so every debug invocation overflows on
//! Windows while release builds stay comfortably small. Raising the PE
//! stack reserve to 8 MiB gives the main thread the same budget on every
//! platform, for the binary and for this crate's test executables alike.
//! It does not reach a test itself: libtest runs each test on a thread of
//! its own with 2 MiB on every platform, so a test that parses the CLI
//! relies on the command tree staying small (see the guard test
//! `the_command_tree_builds_and_parses_on_a_small_stack` in main.rs).
//! (Command futures are additionally built inside a dedicated deep-stack
//! thread; see `on_runtime_value` in main.rs.)
//!
//! A `cuda` build links the CUDA driver's import library, `cuda.lib`, which
//! asks for the static C runtime (`libcmt`) while everything else uses the
//! DLL one. The linker is told to skip it, so there is one runtime and no
//! `LNK4098` warning.

fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os == "windows" && env == "msvc" {
        println!("cargo:rustc-link-arg=/STACK:8388608");
        if std::env::var_os("CARGO_FEATURE_CUDA").is_some() {
            println!("cargo:rustc-link-arg=/NODEFAULTLIB:libcmt");
        }
    }
}

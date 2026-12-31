//! `crystalline gpu` as a program: its help, and its answer on a system that
//! has no add-on.

#[cfg(not(all(windows, target_arch = "x86_64")))]
const COMMANDS: [&[&str]; 7] = [
    &["gpu", "install"],
    &["gpu", "install", "--yes", "--from", "nothing.zip"],
    &["gpu", "remove"],
    &["gpu", "status"],
    &["gpu", "status", "--json"],
    &["gpu", "retry"],
    &["gpu", "list-cards"],
];

#[test]
fn the_help_lists_the_four_commands() {
    let help = |args: &[&str]| {
        let out = crate::common::crystalline().args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(help(&["--help"]).contains("  gpu "));
    let gpu = help(&["gpu", "--help"]);
    for command in ["install", "remove", "status", "retry"] {
        assert!(!gpu.contains("list-cards"), "it is for gpu status only");
        assert!(gpu.contains(&format!("  {command} ")), "{gpu}");
        let text = help(&["gpu", command, "--help"]);
        assert!(text.contains("Exit codes: 0 "), "{text}");
    }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
#[test]
fn another_system_gets_one_line_and_exit_code_2() {
    for args in COMMANDS {
        let home = tempfile::tempdir().unwrap();
        let mut command = crate::common::crystalline_std();
        for (name, value) in crate::common::isolation_env(home.path()) {
            command.env(name, value);
        }
        let before = files(home.path());
        let out = command.args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "The GPU add-on exists only for Windows on x64 processors. Nothing was changed.\n",
            "{args:?}"
        );
        assert_eq!(files(home.path()), before, "{args:?}");
    }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    walkdir::WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .map(|entry| entry.unwrap().into_path())
        .collect()
}

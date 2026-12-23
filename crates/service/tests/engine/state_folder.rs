//! The tests of this crate never get the folders of the person who runs them.

/// No folder is set here on purpose: a test that forgets `ScratchStateDir`
/// must still write nothing of the user's. This holds while the `testing`
/// feature reaches `crystalline_core`'s test guard.
#[test]
fn a_test_that_sets_no_folder_gets_temporary_ones() {
    let temp = std::env::temp_dir();
    for dir in [
        crystalline_core::config::config_dir().unwrap(),
        crystalline_service::maintenance::path().unwrap(),
    ] {
        assert!(
            dir.starts_with(&temp),
            "{}: the guard takes a test binary to be one in a `deps` folder; \
             a cargo change of that layout breaks it",
            dir.display()
        );
    }
}

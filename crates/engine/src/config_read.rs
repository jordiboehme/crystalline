//! One tolerant read of the config file for the running engine.
//!
//! An engine looks at `config.yaml` again after its start, because another
//! process can add a domain to it. Every such read that goes on without the
//! file when it fails runs through [`ConfigReader`], so the failure is in the
//! log (once for each reason, then at most hourly, see [`FailureWatch`]) and
//! the caller has the reason. No file at all is a normal state and no failure: an
//! installation configured by environment variables has none.
//!
//! Startup ([`crate::overlay::load_file`]) and the callers that delete or
//! write on the answer read the file on their own and stay strict. No error
//! of either kind quotes a value of the file.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use crystalline_core::config::{self, ConfigError, GlobalConfig};

use crate::failure_watch::FailureWatch;

/// Why the config file could not be read. The text names a path of this
/// machine, so it is for the machine owner and the log only. The reason never
/// quotes a value of the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the config file {} cannot be read: {reason}", path.display())]
pub struct ConfigReadError {
    /// The file the engine tried to read.
    pub path: PathBuf,
    /// The cause, without the path.
    pub reason: String,
}

/// What a read of the config file found.
#[derive(Debug, Clone)]
// One per read and gone right after it, so a box would save nothing.
#[allow(clippy::large_enum_variant)]
pub enum ConfigFile {
    /// The file as it is, without the environment overlay.
    Read(GlobalConfig),
    /// There is no file at the path.
    Missing,
}

impl ConfigFile {
    /// The configuration to work with: a missing file is the default one.
    pub fn into_config(self) -> GlobalConfig {
        match self {
            ConfigFile::Read(file) => file,
            ConfigFile::Missing => GlobalConfig::default(),
        }
    }
}

/// Reads the config file and logs when that starts to fail and when it works
/// again.
pub struct ConfigReader {
    failures: FailureWatch,
    /// The reason of the last failed read, by path.
    reasons: Mutex<HashMap<String, String>>,
}

impl Default for ConfigReader {
    fn default() -> ConfigReader {
        ConfigReader::new()
    }
}

impl ConfigReader {
    /// A reader that has seen no failure yet.
    pub fn new() -> ConfigReader {
        ConfigReader {
            failures: FailureWatch::new("config file"),
            reasons: Mutex::default(),
        }
    }

    /// The config file at `path`, without the environment overlay. A path
    /// where something is, but that cannot be looked at, is no file or does
    /// not parse, is an error, never an empty configuration.
    pub fn read(&self, path: &Path) -> Result<ConfigFile, ConfigReadError> {
        let key = path.display().to_string();
        match read_file(path) {
            Ok(file) => {
                self.log_success(&key);
                Ok(file)
            }
            Err(reason) => {
                self.log_failure(key, &reason);
                Err(ConfigReadError {
                    path: path.to_path_buf(),
                    reason,
                })
            }
        }
    }

    /// Another reason than the last one for the same path is a new failure,
    /// so the log says at once what is wrong now: a caller who may not read
    /// the reason is sent there.
    fn log_failure(&self, key: String, reason: &str) {
        let mut reasons = self.reasons.lock().unwrap_or_else(|e| e.into_inner());
        if reasons.get(&key).is_some_and(|last| last != reason) {
            self.failures.forget(&key);
        }
        self.failures.failed(&key, reason, Instant::now());
        reasons.insert(key, reason.to_string());
    }

    fn log_success(&self, key: &str) {
        let mut reasons = self.reasons.lock().unwrap_or_else(|e| e.into_inner());
        reasons.remove(key);
        self.failures.succeeded(key);
    }
}

fn read_file(path: &Path) -> Result<ConfigFile, String> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err("it is not a file".to_string()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(ConfigFile::Missing),
        Err(e) => return Err(e.to_string()),
    }
    match config::load_yaml(path) {
        Ok(file) => Ok(ConfigFile::Read(file)),
        // Deleted between the look and the read.
        Err(ConfigError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
            Ok(ConfigFile::Missing)
        }
        Err(ConfigError::Io { source, .. }) => Err(source.to_string()),
        Err(ConfigError::Yaml(message)) => Err(without_values(&message)),
        Err(e) => Err(e.to_string()),
    }
}

/// [`config::load_yaml`] for a caller that says the error on its own
/// ([`crate::overlay::load_file`], a file a person names on the command
/// line): the error quotes no value of the file.
pub fn load_yaml_without_values<T: for<'de> serde::Deserialize<'de>>(
    path: &Path,
) -> Result<T, ConfigError> {
    config::load_yaml(path).map_err(|error| match error {
        ConfigError::Yaml(message) => ConfigError::Yaml(without_values(&message)),
        other => other,
    })
}

/// A YAML error without the value it quotes. The parser puts a value of the
/// wrong type into its message, and the file can hold a database password, a
/// client secret or a webhook secret. The setting, what was expected and the
/// line and column stay.
///
/// Whichever marker stands first in the message says which kind of message it
/// is: everything after it can be text of the file, other markers included.
fn without_values(message: &str) -> String {
    // The checks of our own settings: `<rule>, got '<value>' at line 2 column 3`
    let own = message.find(", got ");
    // `invalid type: string "<value>", expected a map at line 2 column 3`
    let quoting = ["invalid type: ", "invalid value: ", "unknown variant "]
        .iter()
        .filter_map(|form| message.find(form).map(|at| at + form.len()))
        .min();
    match (own, quoting) {
        (Some(at), quoting) if quoting.is_none_or(|start| at < start) => {
            format!("{}{}", &message[..at], position(&message[at..]))
        }
        (_, Some(start)) => {
            let (before, rest) = message.split_at(start);
            // The last one: the value itself can hold the same words.
            let (found, after) = match rest.rfind(", expected ") {
                Some(at) => rest.split_at(at),
                None => (rest, position(rest)),
            };
            // The kind of the value stands before its quote.
            let kind = found.split(['"', '`']).next().unwrap_or_default().trim();
            let kept = format!("{before}{kind}");
            format!("{}{after}", kept.trim_end())
        }
        _ => message.to_string(),
    }
}

/// The ` at line 2 column 3` a YAML error ends with, else nothing.
fn position(message: &str) -> &str {
    message
        .rfind(" at line ")
        .map(|at| &message[at..])
        .filter(|tail| {
            tail[" at line ".len()..]
                .split(" column ")
                .all(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use crate::failure_watch::tests::capture;
    use crystalline_core::config::DomainEntry;
    use crystalline_index::{StoreLock, TursoStore};
    use std::sync::Arc;

    const BROKEN: &str = "domains: [this is not: yaml\n  - at all\n";

    fn error_of(text: &str) -> ConfigReadError {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        ConfigReader::new().read(&path).unwrap_err()
    }

    #[test]
    fn a_good_file_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(&path, "domains:\n  eng:\n    path: /srv/eng\n").unwrap();
        let ConfigFile::Read(file) = ConfigReader::new().read(&path).unwrap() else {
            panic!("the file is there");
        };
        assert!(file.domains.contains_key("eng"));
    }

    /// No file is a normal state: no error and nothing in the log.
    #[test]
    fn no_file_is_missing_and_says_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (lines, _guard) = capture();
        for path in ["config.yaml", "no-folder/config.yaml"] {
            let read = ConfigReader::new().read(&tmp.path().join(path)).unwrap();
            assert!(matches!(read, ConfigFile::Missing), "{path}: {read:?}");
        }
        assert_eq!(lines.take(), Vec::<String>::new());
    }

    #[test]
    fn broken_yaml_is_an_error_that_names_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(&path, BROKEN).unwrap();
        let error = ConfigReader::new().read(&path).unwrap_err();
        assert_eq!(error.path, path);
        assert_eq!(
            error.to_string(),
            format!(
                "the config file {} cannot be read: {}",
                path.display(),
                error.reason
            )
        );
        assert!(error.reason.contains(" at line "), "{}", error.reason);
        assert!(
            !error.reason.contains(&path.display().to_string()),
            "the path is said once: {error}"
        );
    }

    #[test]
    fn a_folder_at_the_path_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let error = ConfigReader::new().read(tmp.path()).unwrap_err();
        assert_eq!(error.path, tmp.path());
        assert_eq!(error.reason, "it is not a file");
    }

    #[cfg(unix)]
    #[test]
    fn a_parent_folder_without_permission_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("closed");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("config.yaml");
        std::fs::write(&path, "domains: {}\n").unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        let open_anyway = std::fs::metadata(&path).is_ok();
        let read = ConfigReader::new().read(&path);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        if open_anyway {
            return; // root reads it anyway
        }
        let error = read.unwrap_err();
        assert!(
            error.reason.to_lowercase().contains("permission denied"),
            "{error}"
        );
    }

    /// The YAML parser quotes a value of the wrong type. A secret in it does
    /// not reach the reason, whatever characters it has.
    #[test]
    fn a_value_of_the_file_is_never_in_the_reason() {
        for (text, kept) in [
            (
                "domains: {}\ndatabase: postgres://u:hunter2@h/db\n",
                "database: invalid type: string, expected struct",
            ),
            ("hunter2\n", "invalid type: string, expected struct"),
            (
                "domains: {}\ndatabase: 'hunter2\", expected `hunter2` at line 1'\n",
                "database: invalid type: string, expected struct",
            ),
            (
                "database:\n  backend: hunter2\n",
                "unknown variant, expected",
            ),
            (
                "database:\n  backend: 'a`, expected hunter2'\n",
                "unknown variant, expected",
            ),
            (
                "domains: {}\nskills:\n  serve: hunter2\n",
                "skills.serve must be auto, true or false at line ",
            ),
            (
                "domains: {}\nskills:\n  serve: \"x' at line hunter2\"\n",
                "skills.serve must be auto, true or false at line ",
            ),
            // A value that itself holds a phrase of the other kind of message.
            (
                "domains: {}\nskills:\n  serve: 'unknown variant hunter2'\n",
                "skills.serve must be auto, true or false at line ",
            ),
            (
                "domains: {}\nskills:\n  serve: 'invalid type: hunter2, expected hunter2'\n",
                "skills.serve must be auto, true or false at line ",
            ),
            (
                "domains: {}\ndatabase: 'a, got hunter2'\n",
                "database: invalid type: string, expected struct",
            ),
        ] {
            let reason = error_of(text).reason;
            assert!(!reason.contains("hunter2"), "{text}: {reason}");
            assert!(reason.contains(kept), "{text}: {reason}");
        }
    }

    #[test]
    fn a_lasting_failure_warns_once_and_a_good_read_ends_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(&path, BROKEN).unwrap();
        let reader = ConfigReader::new();
        let (lines, _guard) = capture();
        for _ in 0..10 {
            reader.read(&path).unwrap_err();
        }
        let failed = lines.take();
        let warned: Vec<&String> = failed.iter().filter(|l| l.contains("WARN")).collect();
        assert_eq!(warned.len(), 1, "{failed:?}");
        assert!(warned[0].contains("config file failing"), "{warned:?}");
        assert!(
            warned[0].contains(&format!("{:?}", path.display().to_string())),
            "{warned:?}"
        );
        assert!(
            failed.iter().skip(1).all(|l| l.contains("DEBUG")),
            "{failed:?}"
        );

        std::fs::write(&path, "domains: {}\n").unwrap();
        for _ in 0..3 {
            reader.read(&path).unwrap();
        }
        let good = lines.take();
        assert_eq!(good.len(), 1, "{good:?}");
        assert!(
            good[0].contains("INFO") && good[0].contains("config file recovered"),
            "{good:?}"
        );
    }

    /// A caller who is not the owner is sent to the log, so the log has the
    /// reason that holds now: another one is a warning at once.
    #[test]
    fn another_reason_warns_at_once_and_the_same_one_stays_quiet() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        let reader = ConfigReader::new();
        let (lines, _guard) = capture();
        for (text, reason) in [
            (BROKEN, " at line "),
            ("database: hunter2\n", "database: invalid type"),
            ("domains: 7\n", "domains: invalid type"),
        ] {
            std::fs::write(&path, text).unwrap();
            for _ in 0..3 {
                reader.read(&path).unwrap_err();
            }
            let said = lines.take();
            let warned: Vec<&String> = said.iter().filter(|l| l.contains("WARN")).collect();
            assert_eq!(warned.len(), 1, "{text}: {said:?}");
            assert!(warned[0].contains("config file failing"), "{warned:?}");
            assert!(warned[0].contains(reason), "{warned:?}");
        }
        std::fs::write(&path, "domains: {}\n").unwrap();
        reader.read(&path).unwrap();
        let good = lines.take();
        assert_eq!(good.len(), 1, "{good:?}");
        assert!(good[0].contains("config file recovered"), "{good:?}");
    }

    /// Every tolerant caller of the engine shares one reader, so a broken
    /// file is one warning however many lookups run into it.
    #[tokio::test]
    async fn the_lookups_of_an_engine_warn_once_together() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(&path, BROKEN).unwrap();
        let mut held = GlobalConfig::default();
        held.domains
            .insert("eng".to_string(), DomainEntry::file(tmp.path().join("eng")));
        let engine = Engine::new(
            Arc::new(StoreLock::new(TursoStore::open_in_memory().await.unwrap())),
            held,
            None,
            Some(path),
        )
        .with_state_dir(tmp.path().join("state"));

        let (lines, _guard) = capture();
        for _ in 0..3 {
            assert!(engine.registered_domain_names().contains("eng"));
            assert!(engine.routing_config().0.domains.contains_key("eng"));
            assert!(engine.routing_text().contains("eng"));
            assert!(!engine.discover_registered_domain("ideas"));
        }
        let warned: Vec<String> = lines
            .take()
            .into_iter()
            .filter(|l| l.contains("WARN") && l.contains("config file"))
            .collect();
        assert_eq!(warned.len(), 1, "{warned:?}");
    }
}

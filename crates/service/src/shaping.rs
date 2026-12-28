//! The `CRYSTALLINE_*` variables that shape what a daemon serves, and what a
//! client says when the running daemon was started without one it sets.
//!
//! A daemon the Windows sign-in task starts runs with Task Scheduler's
//! environment, so a variable set only in a shell never reaches it. Outside
//! Claude Desktop's package the task stands in for a refused spawn only
//! when no shaping variable is set here (`instance::after_refused_breakaway`),
//! and `status` and `doctor` name a variable that explains a difference
//! between the running daemon and what this shell would have started. A
//! daemon on another config file is named even when no variable explains it.

use std::ffi::OsString;
use std::path::Path;

use serde::Serialize;

use crate::instance::{HolderFacts, HttpBinding};

/// Shaping variables read outside the settings registry. Every registry
/// key's variable is shaping too, see [`is_shaping`].
const SHAPING_NAMES: &[&str] = &[
    crate::overlay::CONFIG_PATH_ENV,
    crate::overlay::GITHUB_TOKEN_ENV,
    "CRYSTALLINE_GITHUB_TOKEN_FILE",
    crate::overlay::GITHUB_APP_ID_ENV,
    crate::overlay::GITHUB_APP_CLIENT_ID_ENV,
    crate::overlay::GITHUB_APP_CLIENT_SECRET_ENV,
    "CRYSTALLINE_GITHUB_APP_CLIENT_SECRET_FILE",
    crate::overlay::GITHUB_APP_PRIVATE_KEY_ENV,
    "CRYSTALLINE_GITHUB_APP_PRIVATE_KEY_FILE",
    crate::overlay::GITHUB_APP_WEBHOOK_SECRET_ENV,
    "CRYSTALLINE_GITHUB_APP_WEBHOOK_SECRET_FILE",
    "CRYSTALLINE_MODELS_DIR",
    "CRYSTALLINE_HEARTBEAT_SECS",
    "CRYSTALLINE_STALE_SECS",
    "CRYSTALLINE_ADMIN_NAME",
    "CRYSTALLINE_ADMIN_NAME_FILE",
    "CRYSTALLINE_ADMIN_PASSWORD",
    "CRYSTALLINE_ADMIN_PASSWORD_FILE",
    "CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET_FILE",
    "CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET_FILE",
    "CRYSTALLINE_SETUP_TOKEN",
    "CRYSTALLINE_SETUP_TOKEN_FILE",
    crystalline_remote::sealed::KEY_ENV,
    crystalline_remote::sealed::KEY_FILE_ENV,
];

/// Every name under these prefixes is shaping: env-defined domains and the
/// connected server from the environment.
const SHAPING_PREFIXES: &[&str] = &[crate::overlay::DOMAIN_ENV_PREFIX, "CRYSTALLINE_REMOTE_"];

/// Variables only a client reads for itself: the install channel marker, the
/// Claude Desktop launcher's version, the binary path the extension pins for
/// its launcher and the Apple Silicon acceleration switch. The process
/// tuning variables sit here too: the read connections, the log format, the
/// embedding threads and the metrics change how a daemon runs, never what it
/// serves.
/// The thread marker in particular is set by every process of this binary,
/// so as a shaping variable it would be "set here" in every shell.
const CLIENT_ONLY: &[&str] = &[
    crystalline_core::desktop_extension::BINARY_ENV,
    crate::overlay::CHANNEL_ENV,
    crate::overlay::LAUNCHER_VERSION_ENV,
    crystalline_index::ACCELERATION_ENV,
    crystalline_index::reader::READ_CONNECTIONS_ENV,
    crate::logging::LOG_FORMAT_VAR,
    crate::logging::EMBED_THREADS_VAR,
    crate::logging::EMBED_THREADS_FROM_VAR,
    crate::metrics::METRICS_VAR,
    crate::metrics::DOMAINS_VAR,
    crate::metrics::USAGE_VAR,
];

/// Test seams, never shaping.
const CLIENT_ONLY_PREFIX: &str = "CRYSTALLINE_TEST_";

/// Whether `name` is a variable only a client reads.
pub fn is_client_only(name: &str) -> bool {
    name.starts_with(CLIENT_ONLY_PREFIX) || CLIENT_ONLY.contains(&name)
}

/// Whether `name` changes what a daemon serves when it is set where the
/// daemon starts.
pub fn is_shaping(name: &str) -> bool {
    if is_client_only(name) {
        return false;
    }
    SHAPING_NAMES.contains(&name)
        || SHAPING_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || crate::settings::registry()
            .iter()
            .any(|spec| spec.env_var() == name)
}

/// The shaping variables among `vars` that carry a value, by name, sorted
/// and each once. An empty value is unset, as everywhere in the overlay.
pub fn shaping_set_in(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<String> {
    let mut names: Vec<String> = vars
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .filter_map(|(name, _)| name.into_string().ok())
        .filter(|name| is_shaping(name))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// [`shaping_set_in`] of this process's environment.
pub fn shaping_set_here() -> Vec<String> {
    shaping_set_in(std::env::vars_os())
}

/// `path` as both sides of the comparison spell it: absolute first, because
/// a relative path to a file that does not exist yet would stay relative.
pub fn canonical_config_path(path: &Path) -> String {
    crystalline_engine::canonical_path_text(&crate::instance::absolute_for_daemon(path))
}

/// What this client would have started: its config file (through the same
/// resolution a daemon uses, so a packaged client compares the real
/// Roaming folder and not the package's view), its HTTP binding and the
/// shaping variables set here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientView {
    pub config_path: String,
    pub http: HttpBinding,
    pub set: Vec<String>,
}

impl ClientView {
    pub fn of(loaded: &crate::overlay::LoadedConfig, set: Vec<String>) -> ClientView {
        ClientView {
            config_path: canonical_config_path(&loaded.path),
            http: match crate::daemon::resolve_http(None, &loaded.effective) {
                Some(addr) => HttpBinding::Bound(addr),
                None => HttpBinding::Off,
            },
            set,
        }
    }
}

/// One way the running daemon differs from what this client would have
/// started, and the variable set here that explains it, if one does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigMismatch {
    /// `None` when no variable set here explains the difference. Only a
    /// config file is reported then: see [`ConfigMismatch::is_config_file`].
    pub variable: Option<String>,
    /// What the daemon serves, as a person reads it.
    pub daemon: String,
    /// What this client's variable says.
    pub here: String,
}

impl ConfigMismatch {
    /// Whether the difference is the config file, explained by a variable or
    /// not. The other one is the HTTP address.
    pub fn is_config_file(&self) -> bool {
        self.variable
            .as_deref()
            .is_none_or(|name| name == crate::overlay::CONFIG_PATH_ENV)
    }

    /// The line for this platform: see [`ConfigMismatch::line_for`].
    pub fn line(&self) -> String {
        self.line_for(cfg!(windows))
    }

    /// The line a person reads. On Windows the daemon a client could not
    /// shape is the one the sign-in task started, which reads the system
    /// environment, so the line names the task and the user environment
    /// variable. Elsewhere there is no such task, so the line says only that
    /// the daemon was started without this shell's environment. A parameter
    /// rather than a `cfg`, so both wordings are tested on every platform.
    pub fn line_for(&self, windows: bool) -> String {
        let Some(variable) = self.variable.as_deref() else {
            return format!(
                "The daemon uses another config file than this command. The daemon reads {} and this command reads {}, so a domain or a setting in one file can be missing in the other. To use the file of this command, stop the daemon (`crystalline ctl shutdown`) and start it from this shell.",
                self.daemon, self.here
            );
        };
        if windows {
            format!(
                "The daemon serves {}, not {} from {}: a daemon the sign-in task started reads the system environment. Set {} as a user environment variable, or stop the daemon (`crystalline ctl shutdown`) and start it from this shell.",
                self.daemon, self.here, variable, variable
            )
        } else {
            format!(
                "The daemon serves {}, not {} from {}: the daemon was started without this shell's environment. Stop it (`crystalline ctl shutdown`) and start it from this shell, or set {} where it starts.",
                self.daemon, self.here, variable, variable
            )
        }
    }
}

/// A canonical Windows path without its verbatim prefix, as a person reads
/// it.
pub fn without_verbatim(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

/// Whether `a` and `b` name the same config file. The verbatim prefix never
/// counts, and with `fold_case` (Windows) neither does the case of any
/// letter: a path that does not exist yet cannot be canonicalized, so it is
/// compared as typed, and `C:\Users\ÖZLEM` and `c:\users\özlem` are one
/// folder there.
fn same_path(a: &str, b: &str, fold_case: bool) -> bool {
    let (a, b) = (without_verbatim(a), without_verbatim(b));
    if fold_case {
        // Unicode lowercase, not the NTFS upcase table: they differ for a few
        // characters only, and a difference here shows one extra mismatch
        // note, nothing more.
        a.chars()
            .flat_map(char::to_lowercase)
            .eq(b.chars().flat_map(char::to_lowercase))
    } else {
        a == b
    }
}

/// Whether the daemon's config file is this client's too when no variable
/// here explains a difference. A false alarm is worse than silence, so the
/// case of a letter counts on no system, and a client inside an app package
/// may spell the real Roaming folder as the package's own `LocalCache` one.
/// Where the real one is that client cannot tell (a company can put it on a
/// share), so the same file name below any folder is silent. The daemon's
/// side is taken as it is: a daemon that names a file in a `LocalCache`
/// reads a private copy.
fn same_file_unexplained(daemon: &str, here: &str) -> bool {
    same_path(daemon, here, true)
        || below_the_package(here).is_some_and(|name| {
            !crystalline_core::config::names_package_local_cache(Path::new(daemon))
                && daemon.to_lowercase().ends_with(&name)
        })
}

/// What stands in `path` after `\Packages\<package>\LocalCache\Roaming`, in
/// lower case and with its leading separator; `None` for a path that is not
/// in there.
fn below_the_package(path: &str) -> Option<String> {
    let path = path.to_lowercase();
    let parts: Vec<&str> = path.split('\\').collect();
    let at = parts
        .windows(4)
        .position(|w| w[0] == "packages" && w[2] == "localcache" && w[3] == "roaming")?;
    let below = &parts[at + 4..];
    (!below.is_empty()).then(|| format!("\\{}", below.join("\\")))
}

fn describe_http(binding: &HttpBinding) -> String {
    match binding {
        HttpBinding::Bound(addr) => addr.clone(),
        _ => "no HTTP endpoint".to_string(),
    }
}

/// The differences between the holder and this client: another config file
/// always, another HTTP address only when a shaping variable set here
/// explains it. A fact the holder did not give is unknown and says nothing.
/// The MCP session is never refused over any of it.
pub fn config_mismatches(facts: &HolderFacts, here: &ClientView) -> Vec<ConfigMismatch> {
    mismatches_with(facts, here, cfg!(windows))
}

pub(crate) fn mismatches_with(
    facts: &HolderFacts,
    here: &ClientView,
    fold_case: bool,
) -> Vec<ConfigMismatch> {
    let set = |name: &str| here.set.iter().any(|s| s == name);
    let mut found = Vec::new();
    let explained = set(crate::overlay::CONFIG_PATH_ENV);
    if let Some(daemon) = facts.config_path.as_deref()
        && !(if explained {
            same_path(daemon, &here.config_path, fold_case)
        } else {
            same_file_unexplained(daemon, &here.config_path)
        })
    {
        found.push(ConfigMismatch {
            variable: explained.then(|| crate::overlay::CONFIG_PATH_ENV.to_string()),
            daemon: without_verbatim(daemon).to_string(),
            here: without_verbatim(&here.config_path).to_string(),
        });
    }
    let http_var = "CRYSTALLINE_SERVICE_HTTP";
    if let Some(daemon) = facts.http.as_ref()
        && *daemon != HttpBinding::Unrecorded
        && set(http_var)
        && *daemon != here.http
    {
        found.push(ConfigMismatch {
            variable: Some(http_var.to_string()),
            daemon: describe_http(daemon),
            here: describe_http(&here.http),
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(pairs: &[(&str, &str)]) -> Vec<String> {
        shaping_set_in(
            pairs
                .iter()
                .map(|(k, v)| (std::ffi::OsString::from(k), std::ffi::OsString::from(v))),
        )
    }

    /// A new settings key cannot be forgotten: its variable is shaping the
    /// moment it is in the registry.
    #[test]
    fn every_settings_key_variable_shapes_the_daemon() {
        for spec in crate::settings::registry() {
            assert!(
                is_shaping(&spec.env_var()),
                "{} is not shaping",
                spec.env_var()
            );
        }
    }

    /// Every variable the overlay skips as read elsewhere is either shaping
    /// or client only, so a new one has to be put in one of the two lists.
    #[test]
    fn every_reserved_variable_is_classified() {
        for name in crate::overlay::RESERVED_VARS {
            assert!(
                is_shaping(name) || is_client_only(name),
                "{name} is neither shaping nor client only: add it to SHAPING_NAMES or CLIENT_ONLY in shaping.rs"
            );
        }
    }

    #[test]
    fn the_new_variables_are_no_unknown_settings() {
        for name in [
            "CRYSTALLINE_METRICS",
            "CRYSTALLINE_METRICS_DOMAINS",
            "CRYSTALLINE_METRICS_USAGE",
        ] {
            assert!(is_client_only(name), "{name}");
            assert!(set(&[(name, "true")]).is_empty(), "{name}");
        }
    }

    #[test]
    fn the_shaping_set_names_what_a_daemon_reads_at_start() {
        for name in [
            "CRYSTALLINE_CONFIG",
            "CRYSTALLINE_DOMAINS_ROOT",
            "CRYSTALLINE_MODELS_DIR",
            "CRYSTALLINE_SERVICE_HTTP",
            "CRYSTALLINE_DATABASE_URL",
            "CRYSTALLINE_AUTH_ANONYMOUS",
            "CRYSTALLINE_GITHUB_ENABLED",
            "CRYSTALLINE_GITHUB_TOKEN",
            "CRYSTALLINE_DOMAIN_NOTES",
            "CRYSTALLINE_DOMAIN_NOTES_ORIGIN",
            "CRYSTALLINE_REMOTE_URL",
            "CRYSTALLINE_REMOTE_TOKEN",
            "CRYSTALLINE_ADMIN_PASSWORD_FILE",
            "CRYSTALLINE_SECRET_KEY",
            "CRYSTALLINE_SECRET_KEY_FILE",
            "CRYSTALLINE_HEARTBEAT_SECS",
        ] {
            assert_eq!(set(&[(name, "x")]), [name.to_string()], "{name}");
        }
        for name in [
            "CRYSTALLINE_TEST_DAEMON_TASK",
            "CRYSTALLINE_TEST_DESKTOP_OPEN",
            "CRYSTALLINE_TEST_NO_KEYCHAIN",
            "CRYSTALLINE_CHANNEL",
            "CRYSTALLINE_LAUNCHER_VERSION",
            "CRYSTALLINE_BINARY",
            "CRYSTALLINE_ACCELERATION",
            "CRYSTALLINE_READ_CONNECTIONS",
            "CRYSTALLINE_LOG_FORMAT",
            "CRYSTALLINE_EMBED_THREADS",
            "CRYSTALLINE_EMBED_THREADS_FROM",
            "CRYSTALLINE_NOT_A_SETTING",
            "PATH",
        ] {
            assert!(set(&[(name, "x")]).is_empty(), "{name} is client only");
        }
        assert!(
            set(&[("CRYSTALLINE_SERVICE_HTTP", "")]).is_empty(),
            "an empty value is unset"
        );
        assert_eq!(
            set(&[
                ("CRYSTALLINE_SERVICE_HTTP", "false"),
                ("CRYSTALLINE_CONFIG", "/c.yaml"),
                ("CRYSTALLINE_SERVICE_HTTP", "false"),
            ]),
            [
                "CRYSTALLINE_CONFIG".to_string(),
                "CRYSTALLINE_SERVICE_HTTP".to_string()
            ],
            "sorted, each once"
        );
    }

    fn facts(config_path: Option<&str>, http: Option<HttpBinding>) -> HolderFacts {
        HolderFacts {
            pid: 1,
            version: crystalline_core::VERSION.to_string(),
            mcp_line_options: true,
            runs_in: None,
            start: None,
            state_dir: None,
            config_path: config_path.map(str::to_string),
            http,
            standby: None,
        }
    }

    fn here(config_path: &str, http: HttpBinding, set: &[&str]) -> ClientView {
        ClientView {
            config_path: config_path.to_string(),
            http,
            set: set.iter().map(|s| s.to_string()).collect(),
        }
    }

    const LINE_HTTP: &str = "The daemon serves no HTTP endpoint, not 127.0.0.1:7499 from CRYSTALLINE_SERVICE_HTTP: a daemon the sign-in task started reads the system environment. Set CRYSTALLINE_SERVICE_HTTP as a user environment variable, or stop the daemon (`crystalline ctl shutdown`) and start it from this shell.";
    const LINE_HTTP_ELSEWHERE: &str = "The daemon serves no HTTP endpoint, not 127.0.0.1:7499 from CRYSTALLINE_SERVICE_HTTP: the daemon was started without this shell's environment. Stop it (`crystalline ctl shutdown`) and start it from this shell, or set CRYSTALLINE_SERVICE_HTTP where it starts.";

    #[test]
    fn a_difference_a_variable_set_here_explains_is_one_line() {
        let found = mismatches_with(
            &facts(
                Some("/home/ada/.config/crystalline/config.yaml"),
                Some(HttpBinding::Off),
            ),
            &here(
                "/home/ada/.config/crystalline/config.yaml",
                HttpBinding::Bound("127.0.0.1:7499".to_string()),
                &["CRYSTALLINE_SERVICE_HTTP"],
            ),
            false,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].variable.as_deref(),
            Some("CRYSTALLINE_SERVICE_HTTP")
        );
        assert_eq!(found[0].line_for(true), LINE_HTTP);
        assert_eq!(found[0].line_for(false), LINE_HTTP_ELSEWHERE);
        assert_eq!(
            found[0].line(),
            if cfg!(windows) {
                LINE_HTTP
            } else {
                LINE_HTTP_ELSEWHERE
            },
            "the platform picks the wording"
        );

        let config = mismatches_with(
            &facts(
                Some("/home/ada/.config/crystalline/config.yaml"),
                Some(HttpBinding::Bound("127.0.0.1:7411".to_string())),
            ),
            &here(
                "/work/team.yaml",
                HttpBinding::Bound("127.0.0.1:7411".to_string()),
                &["CRYSTALLINE_CONFIG"],
            ),
            false,
        );
        assert_eq!(
            config[0].line_for(true),
            "The daemon serves /home/ada/.config/crystalline/config.yaml, not /work/team.yaml from CRYSTALLINE_CONFIG: a daemon the sign-in task started reads the system environment. Set CRYSTALLINE_CONFIG as a user environment variable, or stop the daemon (`crystalline ctl shutdown`) and start it from this shell."
        );
        assert_eq!(
            config[0].line_for(false),
            "The daemon serves /home/ada/.config/crystalline/config.yaml, not /work/team.yaml from CRYSTALLINE_CONFIG: the daemon was started without this shell's environment. Stop it (`crystalline ctl shutdown`) and start it from this shell, or set CRYSTALLINE_CONFIG where it starts."
        );
    }

    /// Another config file is always worth a line: a person whose daemon
    /// reads another file sees their domains missing and no reason for it.
    /// Another HTTP address no variable here explains stays silent, and so
    /// does a holder that did not say (a 0.24.0 daemon, or `unrecorded`).
    #[test]
    fn a_config_file_nothing_here_explains_is_reported_and_http_is_not() {
        let http_here = HttpBinding::Bound("127.0.0.1:7499".to_string());
        let unexplained = here(
            "/a/config.yaml",
            http_here.clone(),
            &["CRYSTALLINE_DATABASE_URL"],
        );
        let found = mismatches_with(
            &facts(Some("/b/config.yaml"), Some(HttpBinding::Off)),
            &unexplained,
            false,
        );
        assert_eq!(
            found,
            [ConfigMismatch {
                variable: None,
                daemon: "/b/config.yaml".to_string(),
                here: "/a/config.yaml".to_string(),
            }]
        );
        assert!(found[0].is_config_file());
        for windows in [true, false] {
            assert_eq!(
                found[0].line_for(windows),
                "The daemon uses another config file than this command. The daemon reads /b/config.yaml and this command reads /a/config.yaml, so a domain or a setting in one file can be missing in the other. To use the file of this command, stop the daemon (`crystalline ctl shutdown`) and start it from this shell."
            );
        }
        assert!(
            mismatches_with(&facts(None, Some(HttpBinding::Off)), &unexplained, false).is_empty(),
            "a daemon that does not say which file it reads"
        );
        let explained = here(
            "/a/config.yaml",
            http_here,
            &["CRYSTALLINE_CONFIG", "CRYSTALLINE_SERVICE_HTTP"],
        );
        assert!(
            mismatches_with(&facts(None, None), &explained, false).is_empty(),
            "a 0.24.0 daemon"
        );
        assert!(
            mismatches_with(
                &facts(None, Some(HttpBinding::Unrecorded)),
                &explained,
                false
            )
            .is_empty(),
            "a holder that recorded nothing"
        );
    }

    const REAL: &str = r"C:\Users\Ada\AppData\Roaming\crystalline\config.yaml";
    const PRIVATE: &str = r"C:\Users\Ada\AppData\Local\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming\crystalline\config.yaml";

    /// A daemon that reads Claude Desktop's private copy serves other
    /// domains than this machine's own file names. The other way round is
    /// only a spelling (the test below), so the two sides are not alike.
    #[test]
    fn a_daemon_on_the_private_copy_of_a_package_is_reported() {
        let daemon = facts(Some(&format!(r"\\?\{PRIVATE}")), None);
        for fold_case in [true, false] {
            let found = mismatches_with(&daemon, &here(REAL, HttpBinding::Off, &[]), fold_case);
            assert_eq!(
                found,
                [ConfigMismatch {
                    variable: None,
                    daemon: PRIVATE.to_string(),
                    here: REAL.to_string(),
                }]
            );
            for same in [PRIVATE.to_string(), PRIVATE.to_lowercase()] {
                assert!(
                    mismatches_with(&daemon, &here(&same, HttpBinding::Off, &[]), fold_case)
                        .is_empty(),
                    "both read the private copy: {same}"
                );
            }
        }
    }

    /// Roaming does not have to stand beside `AppData\Local`: a company can
    /// put it on a share. A client that names the package's folder cannot
    /// know where, so the same file name below any Roaming is silent.
    #[test]
    fn a_roaming_folder_on_a_share_is_no_other_config_file() {
        for daemon in [
            r"\\?\UNC\files\home\ada\Roaming\crystalline\config.yaml",
            r"H:\Roaming\Crystalline\config.yaml",
        ] {
            let found = mismatches_with(
                &facts(Some(daemon), None),
                &here(PRIVATE, HttpBinding::Off, &[]),
                true,
            );
            assert!(found.is_empty(), "{found:?}");
        }
        let another_package = PRIVATE.replace("Claude_pzs8sxrjxfjjc", "Claude_other");
        let found = mismatches_with(
            &facts(Some(&another_package), None),
            &here(PRIVATE, HttpBinding::Off, &[]),
            true,
        );
        assert_eq!(found.len(), 1, "a private copy of another package");
    }

    /// `serve --config team.yaml` before the file exists: a relative path
    /// says nothing to a person in another folder, and compares with nothing.
    #[test]
    fn a_relative_config_path_is_shown_absolute() {
        let shown = canonical_config_path(Path::new("no-such-team.yaml"));
        let folder = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        assert_eq!(
            shown,
            folder.join("no-such-team.yaml").display().to_string()
        );
    }

    /// The package's folder is taken for the real one only where Windows
    /// redirects it: another file in there is another file.
    #[test]
    fn another_file_inside_the_package_folder_is_still_another_file() {
        let other = PRIVATE.replace("config.yaml", "other.yaml");
        let found = mismatches_with(
            &facts(Some(REAL), None),
            &here(&other, HttpBinding::Off, &[]),
            true,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].here, other, "shown as this command spells it");
    }

    /// `CRYSTALLINE_CONFIG` set here keeps its own line, and there is one
    /// line for the file, never two.
    #[test]
    fn a_config_file_a_variable_explains_is_named_once() {
        let found = mismatches_with(
            &facts(Some("/b/config.yaml"), None),
            &here("/a/config.yaml", HttpBinding::Off, &["CRYSTALLINE_CONFIG"]),
            false,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].variable.as_deref(), Some("CRYSTALLINE_CONFIG"));
        assert!(found[0].is_config_file());
    }

    /// A packaged client with no shaping variable says nothing, however
    /// differently the two sides spell the config path: case, the verbatim
    /// prefix, the package's redirected Roaming folder.
    #[test]
    fn a_client_with_no_variable_set_says_nothing_whatever_the_spelling() {
        let daemon = facts(
            Some(r"\\?\C:\Users\Ada\AppData\Roaming\crystalline\config.yaml"),
            Some(HttpBinding::Bound("127.0.0.1:7411".to_string())),
        );
        for spelled in [
            r"C:\Users\Ada\AppData\Roaming\crystalline\config.yaml",
            r"c:\users\ada\appdata\roaming\crystalline\CONFIG.YAML",
            r"C:\Users\Ada\AppData\Local\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming\crystalline\config.yaml",
        ] {
            let client = here(spelled, HttpBinding::Off, &[]);
            assert!(
                mismatches_with(&daemon, &client, true).is_empty(),
                "{spelled}"
            );
            assert!(
                mismatches_with(&daemon, &client, false).is_empty(),
                "{spelled}"
            );
        }
    }

    /// `CRYSTALLINE_CONFIG` naming the same file in another spelling is no
    /// difference: the verbatim prefix always, the case on Windows.
    #[test]
    fn the_same_file_in_another_spelling_is_the_same_config() {
        let daemon = facts(
            Some(r"\\?\C:\Users\Ada\AppData\Roaming\crystalline\config.yaml"),
            Some(HttpBinding::Off),
        );
        let prefix_only = here(
            r"C:\Users\Ada\AppData\Roaming\crystalline\config.yaml",
            HttpBinding::Off,
            &["CRYSTALLINE_CONFIG"],
        );
        assert!(mismatches_with(&daemon, &prefix_only, false).is_empty());
        let case = here(
            r"c:\users\ada\appdata\roaming\crystalline\config.yaml",
            HttpBinding::Off,
            &["CRYSTALLINE_CONFIG"],
        );
        assert!(
            mismatches_with(&daemon, &case, true).is_empty(),
            "Windows folds case"
        );
        assert_eq!(
            mismatches_with(&daemon, &case, false).len(),
            1,
            "elsewhere case is a difference"
        );
        let shown = &mismatches_with(&daemon, &case, false)[0];
        assert!(
            !shown.daemon.starts_with(r"\\?\"),
            "shown without the verbatim prefix: {shown:?}"
        );
    }

    /// A config path that does not exist yet is compared as it is spelled,
    /// so on Windows the case of every letter folds, not of ASCII alone: a
    /// user folder named with an umlaut is still one file in two spellings.
    #[test]
    fn case_folds_beyond_ascii_on_windows() {
        let daemon = facts(
            Some(r"C:\Users\ÖZLEM\AppData\Roaming\crystalline\config.yaml"),
            Some(HttpBinding::Off),
        );
        let lower = here(
            r"c:\users\özlem\appdata\roaming\crystalline\config.yaml",
            HttpBinding::Off,
            &["CRYSTALLINE_CONFIG"],
        );
        assert!(
            mismatches_with(&daemon, &lower, true).is_empty(),
            "Windows folds Ö and ö like O and o"
        );
        assert_eq!(
            mismatches_with(&daemon, &lower, false).len(),
            1,
            "elsewhere case is still a difference"
        );
    }
}

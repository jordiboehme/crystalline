//! The "ownership and durable state" report: who owns the database, where
//! the accounts live and what is left behind on this machine's disk (spec
//! section F). The daemon logs its one-line form at start; `status` and
//! `doctor` print the block, without a daemon from the owner row alone (a
//! report never opens the store, rule R6).
//!
//! It exists on Postgres only. On Turso there is no block.

use std::path::{Path, PathBuf};

use crystalline_core::config::{AccountsLocation, GlobalConfig};
use crystalline_core::time::Stamp;
use crystalline_index::postgres::OwnerRow;
use serde_json::{Value, json};

/// Where the accounts live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountsLocationKind {
    /// In the Postgres database.
    Postgres,
    /// In a `web-auth.db` file.
    File,
}

impl AccountsLocationKind {
    fn as_str(self) -> &'static str {
        match self {
            AccountsLocationKind::Postgres => "postgres",
            AccountsLocationKind::File => "file",
        }
    }
}

/// What a look at the owner found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerState {
    /// An instance holds the database and its row names it.
    Owned,
    /// An instance holds the database and has not announced itself yet.
    Unannounced,
    /// No instance holds the database.
    Free,
    /// The look failed or ran out of time.
    Unknown(String),
}

/// What a look at the configuration document found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentState {
    /// The document was saved, last at this time.
    Saved(Stamp),
    /// No document is stored yet: the database runs on config.yaml and the
    /// defaults.
    NotSaved,
    /// The document could not be read.
    Unreadable(String),
}

/// Where the settings and the domain registry come from (spec section F).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigState {
    /// The document in the database.
    pub document: DocumentState,
    /// The config.yaml read as the read-only base, `None` when there is no
    /// such file.
    pub base_path: Option<PathBuf>,
    /// The domains config.yaml registers. They cannot be removed, purged or
    /// renamed while the configuration lives in the database.
    pub base_domains: Vec<String>,
}

impl ConfigState {
    /// The state for a base `config` read from `path`, with what the look
    /// at the document found. A path that is no file is no base.
    pub fn new(document: DocumentState, path: &Path, config: Option<&GlobalConfig>) -> Self {
        let base_path = path.is_file().then(|| path.to_path_buf());
        let base_domains = match (&base_path, config) {
            (Some(_), Some(config)) => config.domains.keys().cloned().collect(),
            _ => Vec::new(),
        };
        ConfigState {
            document,
            base_path,
            base_domains,
        }
    }

    fn document_words(&self) -> String {
        match &self.document {
            DocumentState::Saved(at) => format!("configuration document (updated {})", stamp(*at)),
            DocumentState::NotSaved => "configuration document (not saved yet)".to_string(),
            DocumentState::Unreadable(e) => format!("configuration document (not read: {e})"),
        }
    }

    fn base_words(&self) -> String {
        match &self.base_path {
            Some(path) => format!("config.yaml {} read as base", path.display()),
            None => "config.yaml none".to_string(),
        }
    }

    /// The info line about base domains, `None` when config.yaml registers
    /// none.
    pub fn base_domains_line(&self) -> Option<String> {
        let path = self.base_path.as_ref()?;
        (!self.base_domains.is_empty()).then(|| {
            format!(
                "config.yaml {} registers {} ({}): they cannot be removed, purged or renamed while the configuration lives in the database, so edit that file",
                path.display(),
                match self.base_domains.len() {
                    1 => "1 domain".to_string(),
                    n => format!("{n} domains"),
                },
                self.base_domains.join(", ")
            )
        })
    }
}

/// What a report says about the sealed secrets (spec section D): whether
/// this process has a key and how many rows the database holds. Never a row
/// name, and a missing key fails nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretsState {
    /// Whether `CRYSTALLINE_SECRET_KEY` or `CRYSTALLINE_SECRET_KEY_FILE` is
    /// set for this process. A report does not read the key.
    pub key_configured: bool,
    /// The id of the key the instance seals with, for its own start line
    /// only (spec F). `status` and `doctor` never carry one: they report
    /// whether a key is configured and the number of rows, nothing more.
    pub key_id: Option<String>,
    /// How many sealed secrets the database holds, `None` when not counted.
    pub sealed: Option<u64>,
    /// Why they could not be counted.
    pub error: Option<String>,
}

impl SecretsState {
    fn rows_words(&self) -> String {
        match (&self.sealed, &self.error) {
            (Some(n), _) => format!("{n} sealed in the database"),
            (None, Some(e)) => format!("not counted ({e})"),
            (None, None) => "not counted".to_string(),
        }
    }

    fn line(&self) -> String {
        let key = if self.key_configured {
            "a key is configured".to_string()
        } else {
            format!(
                "no key is configured here ({}), so a GitHub token changes only on the active instance",
                crystalline_remote::sealed::KEY_ENV
            )
        };
        format!("Secrets: {}; {key}", self.rows_words())
    }

    /// The clause of the start line: the key this instance seals with and
    /// how many rows the database holds.
    fn startup_words(&self) -> String {
        match (&self.key_id, self.sealed) {
            (Some(id), Some(n)) => {
                format!("secrets sealed in postgres with key {id} ({})", rows(n))
            }
            (Some(id), None) => format!("secrets sealed in postgres with key {id}"),
            (None, _) => format!("secrets {}", self.rows_words()),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "key_configured": self.key_configured,
            "sealed": self.sealed,
            "error": self.error,
        })
    }
}

/// `n` rows, in words.
pub(crate) fn rows(n: u64) -> String {
    match n {
        1 => "1 row".to_string(),
        n => format!("{n} rows"),
    }
}

/// Where the GitHub App of an instance on Postgres comes from (spec section
/// F). There is no App file there: a saved App is sealed in the database.
/// No variant carries a row name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AppSource {
    /// The `CRYSTALLINE_GITHUB_APP_*` variables.
    Env,
    /// The `CRYSTALLINE_GITHUB_APP_*` variables are set, but they do not
    /// make an App that can be used; why, in the overlay's words.
    EnvUnusable(String),
    /// A row of the sealed vault, read by the instance that has the key.
    Vault,
    /// No App is configured.
    #[default]
    None,
    /// A report without the vault: a saved App would be sealed in the
    /// database, which the report does not read.
    NotChecked,
    /// The vault could not be read.
    Unread,
}

impl AppSource {
    fn as_str(&self) -> &'static str {
        match self {
            AppSource::Env => "env",
            AppSource::EnvUnusable(_) => "env_error",
            AppSource::Vault => "vault",
            AppSource::None => "none",
            AppSource::NotChecked => "not_checked",
            AppSource::Unread => "unread",
        }
    }

    fn words(&self) -> String {
        match self {
            AppSource::Env => "from the environment".to_string(),
            AppSource::EnvUnusable(e) => {
                format!("from the environment, but it cannot be used ({e})")
            }
            AppSource::Vault => "sealed in the database".to_string(),
            AppSource::None => "none".to_string(),
            AppSource::NotChecked => {
                "not checked (a saved App would be sealed in the database)".to_string()
            }
            AppSource::Unread => UNREAD_APP.to_string(),
        }
    }

    /// The clause of the start line.
    fn startup_words(&self) -> String {
        match self {
            AppSource::Env => "GitHub App from env".to_string(),
            AppSource::EnvUnusable(_) => "GitHub App from env (unusable)".to_string(),
            AppSource::Vault => "GitHub App from vault".to_string(),
            AppSource::None => "GitHub App none".to_string(),
            AppSource::NotChecked => "GitHub App not checked".to_string(),
            AppSource::Unread => "GitHub App not read".to_string(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "source": self.as_str(),
            "error": match self {
                AppSource::EnvUnusable(e) => Some(e.clone()),
                AppSource::Unread => Some(UNREAD_APP.to_string()),
                _ => None,
            },
        })
    }
}

/// Why the App source is unknown when the vault did not answer. A fixed
/// sentence, so no store error (which may name a row) reaches a report.
const UNREAD_APP: &str =
    "the sealed vault could not be read, so whether an App is saved is not known";

/// The App source the environment decides, `None` when it sets no App.
fn env_app_source(overlay: &crate::EnvOverlay, api_url: Option<&str>) -> Option<AppSource> {
    match overlay.github_app(api_url)? {
        Ok(_) => Some(AppSource::Env),
        Err(e) => Some(AppSource::EnvUnusable(e)),
    }
}

/// How a process signs in to the Postgres database with RDS IAM
/// (`database.iam_auth`), for `status` and `doctor`. Never carries the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseAuth {
    /// What the token is signed for, `user@host:port`; `None` while this
    /// process has made no IAM connection.
    pub signs_for: Option<String>,
    /// The Region the token is signed for, once known.
    pub region: Option<String>,
    /// Where the Region came from: `setting`, `host name` or `AWS chain`.
    pub region_source: Option<String>,
    /// Until when the current token is good; `None` without a good token.
    pub good_until: Option<Stamp>,
    /// The last signing error.
    pub last_error: Option<String>,
}

impl DatabaseAuth {
    /// The line of the block.
    pub fn line(&self) -> String {
        let region = match (&self.region, &self.region_source) {
            (Some(r), Some(from)) => format!(", Region {r} from the {from}"),
            (Some(r), None) => format!(", Region {r}"),
            _ => String::new(),
        };
        match (&self.signs_for, self.good_until, &self.last_error) {
            (None, _, _) => "Database auth: IAM (this process has not signed a token)".to_string(),
            (Some(who), Some(until), None) => format!(
                "Database auth: IAM as {who} (token good until {}{region})",
                stamp(until)
            ),
            (Some(who), Some(until), Some(e)) => format!(
                "Database auth: IAM as {who} (token good until {}{region}; the last refresh failed: {e})",
                stamp(until)
            ),
            (Some(who), None, e) => format!(
                "Database auth: IAM as {who}, no valid token{region}: {}",
                e.as_deref().unwrap_or("none was signed")
            ),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "auth": "iam",
            "signs_for": self.signs_for,
            "region": self.region,
            "region_source": self.region_source,
            "good_until": self.good_until.map(stamp),
            "last_error": self.last_error,
        })
    }
}

/// How this process signs in to `cfg`'s database: `None` with a password,
/// else what its RDS IAM signer holds now. A process signs only when it
/// connects, so a command reports what its own probes signed.
pub fn database_auth_here(cfg: &GlobalConfig) -> Option<DatabaseAuth> {
    if cfg.database().iam_auth != Some(true) {
        return None;
    }
    let state = crystalline_index::postgres::iam_states().into_iter().next();
    Some(match state {
        None => DatabaseAuth {
            signs_for: None,
            region: None,
            region_source: None,
            good_until: None,
            last_error: None,
        },
        Some(s) => DatabaseAuth {
            signs_for: Some(format!("{}@{}:{}", s.user, s.host, s.port)),
            region: s.region,
            region_source: s.region_source.map(str::to_string),
            good_until: s.good_until.and_then(Stamp::from_system_time),
            last_error: s.last_error,
        },
    })
}

/// Put the daemon's own sign-in state (`database_auth` of its `status`
/// answer) in place of the command's in a block from
/// [`DurableStateReport::block_lines`] and [`DurableStateReport::to_json`]:
/// the daemon's signer is the one that keeps the instance connected.
pub fn with_daemon_auth(lines: &mut [String], block: &mut Value, daemon: &Value) {
    if !daemon.is_object() {
        return;
    }
    let text = |key: &str| daemon[key].as_str().map(str::to_string);
    let auth = DatabaseAuth {
        signs_for: text("signs_for"),
        region: text("region"),
        region_source: text("region_source"),
        good_until: daemon["good_until"]
            .as_str()
            .and_then(crystalline_core::time::parse_rfc3339)
            .map(|t| t.stamp()),
        last_error: text("last_error"),
    };
    for line in lines.iter_mut() {
        if line.starts_with("Database auth:") {
            *line = auth.line();
        }
    }
    if let Value::Object(map) = block {
        map.insert("database_auth".to_string(), daemon.clone());
    }
}

/// The ownership and durable state of one Postgres database.
#[derive(Debug, Clone)]
pub struct DurableStateReport {
    /// This process's role: `active`, `standby`, or `none` for a command
    /// that is no instance.
    pub role: String,
    /// The database for people to read: `host:port/db` and the schema, with
    /// no credentials.
    pub database: String,
    /// What the look at the owner found.
    pub owner_state: OwnerState,
    /// The owner row, when an instance holds the database and announced
    /// itself.
    pub owner: Option<OwnerRow>,
    /// Where the accounts live.
    pub accounts: AccountsLocationKind,
    /// Where the settings and the domain registry come from.
    pub config: ConfigState,
    /// The key and the sealed secrets.
    pub secrets: SecretsState,
    /// Where the GitHub App comes from.
    pub github_app: AppSource,
    /// How this process signs in with RDS IAM; `None` with a password.
    pub database_auth: Option<DatabaseAuth>,
    /// One sentence per thing left behind or lost, in the order of the spec.
    pub warnings: Vec<String>,
}

fn stamp(at: Stamp) -> String {
    at.rfc3339_secs_z()
}

/// The sentence for an accounts file left in the state directory, `None`
/// when there is none.
pub(crate) fn leftover_accounts_warning(database: &str) -> Option<String> {
    let state_dir = crystalline_core::config::state_dir().ok()?;
    let leftover = state_dir.join("web-auth.db");
    leftover.exists().then(|| {
        format!(
            "the accounts file {} is not read: on Postgres the accounts live in the database {database}. Move it away once you no longer need it",
            leftover.display()
        )
    })
}

/// The sentence for credential files an earlier run on this disk left in
/// the state directory, `None` when there are none: GitHub token files and
/// the App file or marker under `origins/`, and the sign-in of each
/// connected server under `remote/`. Only their names are looked at; their
/// content is never read. On Postgres every secret is sealed in the
/// database, so none of these is read.
pub(crate) fn leftover_credentials_warning(database: &str) -> Option<String> {
    let state_dir = crystalline_core::config::state_dir().ok()?;
    leftover_credential_files(&state_dir).map(|files| {
        format!(
            "the credential files {} are not read while Postgres is configured: the GitHub tokens, a saved GitHub App and the server sign-ins are sealed in the database {database}. Link GitHub again and sign in to the servers again where needed, then move the files away",
            files.join(", ")
        )
    })
}

/// The credential files under `state_dir`, sorted, `None` when there are
/// none. Read from the directory entries alone.
fn leftover_credential_files(state_dir: &Path) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let origins = state_dir.join("origins");
    for entry in std::fs::read_dir(&origins).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let credential = (name.starts_with("github-token") && name.ends_with(".json"))
            || name == "github-app.json"
            || name == "github-app.present";
        if credential && entry.path().is_file() {
            found.push(entry.path().display().to_string());
        }
    }
    let remote = state_dir.join("remote");
    for entry in std::fs::read_dir(&remote).into_iter().flatten().flatten() {
        let file = entry
            .path()
            .join(crystalline_remote::server_token::CREDENTIAL_FILE);
        if file.is_file() {
            found.push(file.display().to_string());
        }
    }
    found.sort();
    (!found.is_empty()).then_some(found)
}

impl DurableStateReport {
    /// The one info line a Postgres start logs.
    pub fn startup_line(&self) -> String {
        let owner = match &self.owner {
            Some(o) => format!(
                "owner of postgres {} since {}",
                self.database,
                stamp(o.since)
            ),
            None => format!("owner of postgres {}", self.database),
        };
        let auth = match &self.database_auth {
            Some(_) => "; database sign-in RDS IAM",
            None => "",
        };
        format!(
            "durable state: {owner}{auth}; accounts in {}; {}; {}; {}; {}",
            self.accounts.as_str(),
            self.config.document_words(),
            self.config.base_words(),
            self.secrets.startup_words(),
            self.github_app.startup_words()
        )
    }

    /// The block `status` and `doctor` print, one line each.
    pub fn block_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("Database: postgres {}", self.database),
            format!("Role: {}", self.role),
        ];
        lines.extend(self.database_auth.as_ref().map(DatabaseAuth::line));
        lines.push(match (&self.owner_state, &self.owner) {
            (OwnerState::Owned, Some(o)) => format!(
                "Owner: {} ({}pid {}, version {}, since {})",
                o.label,
                o.command
                    .as_deref()
                    .map(|c| format!("running `{c}`, "))
                    .unwrap_or_default(),
                o.pid,
                o.version,
                stamp(o.since)
            ),
            (OwnerState::Owned | OwnerState::Unannounced, _) => {
                "Owner: an instance that has not announced itself yet".to_string()
            }
            (OwnerState::Free, _) => format!(
                "Owner: none. The database {} has no active instance. Start one with `crystalline serve`",
                self.database
            ),
            (OwnerState::Unknown(error), _) => format!(
                "Owner: could not read who owns the database {} ({error})",
                self.database
            ),
        });
        lines.push(format!("Accounts: in {}", self.accounts.as_str()));
        lines.push(format!(
            "Configuration: {}; {}",
            self.config.document_words(),
            self.config.base_words()
        ));
        lines.push(self.secrets.line());
        lines.push(format!("GitHub App: {}", self.github_app.words()));
        lines.extend(
            self.config
                .base_domains_line()
                .map(|l| format!("Note: {l}")),
        );
        lines.extend(self.warnings.iter().map(|w| format!("Warning: {w}")));
        lines
    }

    /// The block as JSON, for `status --json` and `doctor --json`.
    pub fn to_json(&self) -> Value {
        let owner = self.owner.as_ref().map(|o| {
            json!({
                "label": o.label,
                "instance_id": o.instance_id,
                "command": o.command,
                "pid": o.pid,
                "version": o.version,
                "since": stamp(o.since),
            })
        });
        let (state, error) = match &self.owner_state {
            OwnerState::Owned => ("owned", None),
            OwnerState::Unannounced => ("unannounced", None),
            OwnerState::Free => ("free", None),
            OwnerState::Unknown(e) => ("unknown", Some(e.as_str())),
        };
        let (document, updated, document_error) = match &self.config.document {
            DocumentState::Saved(at) => ("saved", Some(stamp(*at)), None),
            DocumentState::NotSaved => ("none", None, None),
            DocumentState::Unreadable(e) => ("unreadable", None, Some(e.as_str())),
        };
        json!({
            "role": self.role,
            "database": self.database,
            "owner_state": state,
            "owner_error": error,
            "owner": owner,
            "accounts": self.accounts.as_str(),
            "config": {
                "document": document,
                "document_updated": updated,
                "document_error": document_error,
                "base_path": self.config.base_path.as_ref().map(|p| p.display().to_string()),
                "base_domains": self.config.base_domains,
            },
            "secrets": self.secrets.to_json(),
            "github_app": self.github_app.to_json(),
            "database_auth": self.database_auth.as_ref().map(DatabaseAuth::to_json),
            "warnings": self.warnings,
        })
    }
}

fn accounts_kind(cfg: &GlobalConfig) -> AccountsLocationKind {
    match crate::claim::accounts_location(cfg) {
        Ok(AccountsLocation::File(_)) | Err(_) => AccountsLocationKind::File,
        Ok(AccountsLocation::Postgres(_)) => AccountsLocationKind::Postgres,
    }
}

/// The report of a command that is no instance (`status`, `doctor`): the
/// owner is read without the lock and without opening the store. `None` on
/// Turso, where there is no block. `role` is what the caller knows of the
/// instance it talked to (`active`, `standby`) or `none`.
pub async fn durable_state_for_command(
    cfg: &GlobalConfig,
    role: &str,
    config_path: Option<&Path>,
) -> Option<DurableStateReport> {
    use crate::claim::Holder;
    let (database, owner_state, owner) = match crate::claim::holder(cfg).await {
        Holder::NotPostgres => return None,
        Holder::Free { database } => (database, OwnerState::Free, None),
        Holder::Here { database, owner } | Holder::Elsewhere { database, owner } => {
            match owner.filter(|o| o.released_at.is_none()) {
                Some(row) => (database, OwnerState::Owned, Some(row)),
                None => (database, OwnerState::Unannounced, None),
            }
        }
        Holder::Unknown { database, error } => (database, OwnerState::Unknown(error), None),
    };
    let config = config_state_for_command(cfg, config_path).await;
    let mut report = report_of(cfg, role, database, owner_state, owner, config);
    // A start logs this before it takes the database (`daemon.rs`), so only
    // a command's report carries it, and the owner's start line is not
    // followed by it twice.
    report.warnings.extend(database_tls_warning(cfg));
    report.secrets = secrets_state_for_command(cfg).await;
    report.github_app = app_source_for_command(cfg);
    Some(report)
}

/// The sentence for a Postgres connection that leaves this machine without
/// `sslmode=verify-full` (see `PgTarget::tls_warning`), `None` when it is
/// protected, stays local, or the backend is not Postgres. Never names a
/// credential.
pub(crate) fn database_tls_warning(cfg: &GlobalConfig) -> Option<String> {
    crystalline_index::postgres::PgTarget::from_config(&cfg.database())
        .ok()?
        .tls_warning()
}

/// The sealed secrets as a command sees them: counted on a lock-free probe
/// connection, which reads no name, no key id and no sealed byte, and
/// whether this process has a key. A count that fails is said in the state
/// and fails nothing.
async fn secrets_state_for_command(cfg: &GlobalConfig) -> SecretsState {
    let key_configured = crate::secret_start::key_variable_set();
    let counted = match crystalline_index::postgres::PgTarget::from_config(&cfg.database()) {
        Ok(target) => crystalline_index::postgres::count_sealed_secrets(&target)
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    let (sealed, error) = match counted {
        Ok(n) => (Some(n), None),
        Err(e) => (None, Some(e)),
    };
    SecretsState {
        key_configured,
        key_id: None,
        sealed,
        error,
    }
}

/// Where the App comes from, as a command sees it: the environment, or
/// else not checked. A report has no vault, and the owner decision keeps a
/// process without the key off the vault, so a saved App is not looked up.
/// Environment variables that cannot be read are an environment error.
fn app_source_for_command(cfg: &GlobalConfig) -> AppSource {
    let api_url = cfg.github.as_ref().and_then(|g| g.api_url.as_deref());
    match crate::EnvOverlay::from_process_env() {
        Ok(overlay) => env_app_source(&overlay, api_url).unwrap_or(AppSource::NotChecked),
        Err(e) => AppSource::EnvUnusable(e.to_string()),
    }
}

/// The configuration state a command sees: the document read on a
/// lock-free probe connection, config.yaml as the base. A document that
/// cannot be read is said in the state and fails nothing.
async fn config_state_for_command(cfg: &GlobalConfig, config_path: Option<&Path>) -> ConfigState {
    let document = read_document_state(cfg).await;
    match crate::overlay::load(config_path) {
        Ok(loaded) => ConfigState::new(document, &loaded.path, Some(&loaded.file)),
        Err(_) => ConfigState {
            document,
            base_path: None,
            base_domains: Vec::new(),
        },
    }
}

/// What the document of `cfg`'s database holds, read without the lock.
async fn read_document_state(cfg: &GlobalConfig) -> DocumentState {
    let target = match crystalline_index::postgres::PgTarget::from_config(&cfg.database()) {
        Ok(target) => target,
        Err(e) => return DocumentState::Unreadable(e.to_string()),
    };
    match crystalline_index::postgres::read_config_document(&target).await {
        Ok(Some(doc)) => DocumentState::Saved(doc.updated_at),
        Ok(None) => DocumentState::NotSaved,
        Err(e) => DocumentState::Unreadable(e.to_string()),
    }
}

/// The report of the instance that owns `database`, for its start: the
/// owner row it just wrote, read back, `document`, what the takeover read
/// of the configuration found (it is not read again), and `secrets`, what
/// the vault install found. A row that cannot be read leaves the line
/// without a time.
pub(crate) async fn durable_state_of_owner(
    loaded: &crate::overlay::LoadedConfig,
    database: &str,
    document: DocumentState,
    secrets: SecretsState,
) -> DurableStateReport {
    let cfg = &loaded.effective;
    let row = match crystalline_index::postgres::PgTarget::from_config(&cfg.database()) {
        Ok(target) => crystalline_index::postgres::read_owner_row(&target)
            .await
            .ok()
            .flatten(),
        Err(_) => None,
    };
    let state = if row.is_some() {
        OwnerState::Owned
    } else {
        OwnerState::Unannounced
    };
    let config = ConfigState::new(document, &loaded.path, loaded.base.as_ref());
    let mut report = report_of(cfg, "active", database.to_string(), state, row, config);
    report.secrets = secrets;
    report.github_app = app_source_of_owner(loaded).await;
    report
}

/// Where the App of the instance that installed its vault comes from: the
/// environment, else the vault, read on a blocking thread of the runtime
/// (never the owner thread). Only the source is said, never the row.
async fn app_source_of_owner(loaded: &crate::overlay::LoadedConfig) -> AppSource {
    let api_url = loaded
        .effective
        .github
        .as_ref()
        .and_then(|g| g.api_url.clone());
    if let Some(source) = env_app_source(&loaded.overlay, api_url.as_deref()) {
        return source;
    }
    // The folder is not read in vault mode: the lookup goes to the vault.
    let dir = crystalline_core::config::origins_state_dir().unwrap_or_default();
    let home = crate::engine::AppHome::new(api_url, dir, false);
    match tokio::task::spawn_blocking(move || home.lookup()).await {
        Ok(Ok(lookup)) if lookup.credentials.is_some() => AppSource::Vault,
        Ok(Ok(_)) => AppSource::None,
        // The error is not passed on: a store error may name the row.
        Ok(Err(_)) | Err(_) => AppSource::Unread,
    }
}

fn report_of(
    cfg: &GlobalConfig,
    role: &str,
    database: String,
    owner_state: OwnerState,
    owner: Option<OwnerRow>,
    config: ConfigState,
) -> DurableStateReport {
    let accounts = accounts_kind(cfg);
    let mut warnings = Vec::new();
    if accounts == AccountsLocationKind::Postgres {
        warnings.extend(leftover_accounts_warning(&database));
    }
    // On Postgres the secrets are sealed in the database whatever holds
    // the accounts, so a credential file on this disk is never read.
    warnings.extend(leftover_credentials_warning(&database));
    DurableStateReport {
        role: role.to_string(),
        database,
        owner_state,
        owner,
        accounts,
        config,
        secrets: SecretsState::default(),
        github_app: AppSource::default(),
        // Read last: the owner read and the document read above are what
        // made this process sign, when it is a command.
        database_auth: database_auth_here(cfg),
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned() -> DurableStateReport {
        DurableStateReport {
            role: "active".to_string(),
            database: "db.internal:5432/c, schema team_a".to_string(),
            owner_state: OwnerState::Owned,
            owner: Some(OwnerRow {
                instance_id: "abc".to_string(),
                label: "prod-a".to_string(),
                command: None,
                pid: 42,
                backend_pid: 7,
                version: "0.33.0".to_string(),
                since: Stamp::from_ymd_hms(2026, 11, 16, 9, 30, 0).unwrap(),
                released_at: None,
            }),
            accounts: AccountsLocationKind::Postgres,
            config: ConfigState {
                document: DocumentState::Saved(Stamp::from_ymd_hms(2026, 11, 17, 8, 0, 0).unwrap()),
                base_path: Some(PathBuf::from("/etc/crystalline/config.yaml")),
                base_domains: vec!["team".to_string(), "docs".to_string()],
            },
            secrets: SecretsState {
                key_configured: true,
                key_id: Some("0123456789abcdef".to_string()),
                sealed: Some(3),
                error: None,
            },
            github_app: AppSource::Vault,
            database_auth: None,
            warnings: vec!["the accounts file /x is not read".to_string()],
        }
    }

    fn iam_auth(good: bool, error: Option<&str>) -> DatabaseAuth {
        DatabaseAuth {
            signs_for: Some("crystalline@kb.abc.eu-central-1.rds.amazonaws.com:5432".to_string()),
            region: Some("eu-central-1".to_string()),
            region_source: Some("host name".to_string()),
            good_until: good.then(|| Stamp::from_ymd_hms(2026, 12, 17, 17, 41, 0).unwrap()),
            last_error: error.map(str::to_string),
        }
    }

    /// With IAM on, the block names the sign-in, the token's end and the
    /// last error, and the JSON carries `auth: iam`.
    #[test]
    fn the_block_names_the_iam_sign_in() {
        let mut report = owned();
        assert!(
            !report
                .block_lines()
                .iter()
                .any(|l| l.starts_with("Database auth"))
        );
        assert!(report.to_json()["database_auth"].is_null());

        report.database_auth = Some(iam_auth(true, None));
        let lines = report.block_lines();
        assert_eq!(
            lines[2],
            "Database auth: IAM as crystalline@kb.abc.eu-central-1.rds.amazonaws.com:5432 (token good until 2026-12-17T17:41:00Z, Region eu-central-1 from the host name)"
        );
        let json = report.to_json();
        assert_eq!(json["database_auth"]["auth"], "iam");
        assert_eq!(json["database_auth"]["good_until"], "2026-12-17T17:41:00Z");
        assert!(report.startup_line().contains("database sign-in RDS IAM"));

        report.database_auth = Some(iam_auth(false, Some("No AWS credentials")));
        assert!(
            report.block_lines()[2].ends_with(
                "no valid token, Region eu-central-1 from the host name: No AWS credentials"
            ),
            "{}",
            report.block_lines()[2]
        );
        let unsigned = DatabaseAuth {
            signs_for: None,
            region: None,
            region_source: None,
            good_until: None,
            last_error: None,
        };
        assert_eq!(
            unsigned.line(),
            "Database auth: IAM (this process has not signed a token)"
        );
    }

    /// The daemon's state takes the place of the command's.
    #[test]
    fn the_daemons_iam_state_replaces_the_commands() {
        let mut report = owned();
        report.database_auth = Some(iam_auth(false, Some("the command could not sign")));
        let mut lines = report.block_lines();
        let mut json = report.to_json();
        let daemon = iam_auth(true, None).to_json();
        with_daemon_auth(&mut lines, &mut json, &daemon);
        assert!(
            lines[2].contains("token good until 2026-12-17T17:41:00Z"),
            "{}",
            lines[2]
        );
        assert_eq!(json["database_auth"], daemon);
        // A daemon without IAM state changes nothing.
        let before = lines.clone();
        with_daemon_auth(&mut lines, &mut json, &Value::Null);
        assert_eq!(lines, before);
    }

    /// The state of a process with IAM on and no signer yet, and none with a
    /// password.
    #[test]
    fn database_auth_here_follows_the_setting() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(database_auth_here(&cfg), None);
        cfg.database = Some(crystalline_core::config::DatabaseConfig {
            backend: crystalline_core::config::DatabaseBackend::Postgres,
            url: Some("postgres://nobody_signed_here@db.example/kb".to_string()),
            iam_auth: Some(true),
            ..Default::default()
        });
        assert!(database_auth_here(&cfg).is_some());
    }

    /// The start line names the owner, the schema, the time and where the
    /// accounts live, and never a credential.
    #[test]
    fn startup_line_names_owner_and_accounts() {
        assert_eq!(
            owned().startup_line(),
            "durable state: owner of postgres db.internal:5432/c, schema team_a since 2026-11-16T09:30:00Z; accounts in postgres; configuration document (updated 2026-11-17T08:00:00Z); config.yaml /etc/crystalline/config.yaml read as base; secrets sealed in postgres with key 0123456789abcdef (3 rows); GitHub App from vault"
        );
    }

    /// The secrets row of the block says whether a key is configured and
    /// how many rows there are, never a key id or a row name; only the start
    /// line names the key id. The App row names where the App comes from,
    /// and an error never carries a store's words.
    #[test]
    fn the_secrets_and_app_rows_name_the_count_and_the_source() {
        let mut report = owned();
        let lines = report.block_lines();
        assert!(
            lines
                .iter()
                .any(|l| l == "Secrets: 3 sealed in the database; a key is configured"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "GitHub App: sealed in the database"),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|l| l.contains("0123456789abcdef")));
        let json = report.to_json();
        assert!(!json.to_string().contains("0123456789abcdef"), "{json}");
        assert_eq!(json["secrets"]["sealed"], 3);
        assert_eq!(json["github_app"]["source"], "vault");

        report.github_app = AppSource::Env;
        assert!(report.startup_line().ends_with("; GitHub App from env"));
        report.github_app = AppSource::None;
        assert!(report.startup_line().ends_with("; GitHub App none"));
        report.github_app = AppSource::NotChecked;
        assert!(
            report
                .block_lines()
                .iter()
                .any(|l| l
                    == "GitHub App: not checked (a saved App would be sealed in the database)")
        );
        assert_eq!(report.to_json()["github_app"]["source"], "not_checked");
        report.github_app = AppSource::Unread;
        assert!(report.startup_line().ends_with("; GitHub App not read"));
        assert_eq!(report.to_json()["github_app"]["error"], UNREAD_APP);
        report.github_app = AppSource::EnvUnusable("the key is not PEM".to_string());
        assert!(
            report.block_lines().iter().any(|l| l
                == "GitHub App: from the environment, but it cannot be used (the key is not PEM)")
        );
        assert_eq!(report.to_json()["github_app"]["source"], "env_error");

        report.secrets = SecretsState {
            key_configured: false,
            key_id: None,
            sealed: Some(0),
            error: None,
        };
        assert!(report.block_lines().iter().any(|l| {
            l.starts_with("Secrets: 0 sealed in the database; no key is configured here")
        }));
    }

    /// Credential files an earlier run left are found by their names alone
    /// (the content is never read), and nothing else in those folders is
    /// named.
    #[test]
    fn leftover_credential_files_are_found_by_name() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(leftover_credential_files(dir.path()), None);
        let origins = dir.path().join("origins");
        std::fs::create_dir_all(origins.join("team")).unwrap();
        for name in [
            "github-token.json",
            "github-token-personal-ada.json",
            "github-app.json",
            "github-app.present",
            "state.json",
        ] {
            std::fs::write(origins.join(name), "not json at all").unwrap();
        }
        let host = dir.path().join("remote").join("kb.example");
        std::fs::create_dir_all(&host).unwrap();
        std::fs::write(host.join("credential.json"), "x").unwrap();
        std::fs::write(dir.path().join("remote").join("sources.json"), "x").unwrap();
        let found = leftover_credential_files(dir.path()).unwrap();
        let expected: Vec<String> = [
            origins.join("github-app.json"),
            origins.join("github-app.present"),
            origins.join("github-token-personal-ada.json"),
            origins.join("github-token.json"),
            host.join("credential.json"),
        ]
        .iter()
        .map(|p| p.display().to_string())
        .collect();
        assert_eq!(found, expected);
    }

    /// The line names the document and the base, says when there is no
    /// document or no base, and the base domains get their own sentence.
    #[test]
    fn startup_line_names_document_and_base() {
        let mut report = owned();
        assert!(report.startup_line().contains(
            "configuration document (updated 2026-11-17T08:00:00Z); config.yaml /etc/crystalline/config.yaml read as base"
        ));
        let note = report.config.base_domains_line().unwrap();
        assert!(note.contains("registers 2 domains (team, docs)"), "{note}");
        assert!(
            note.contains("cannot be removed, purged or renamed"),
            "{note}"
        );
        report.config = ConfigState {
            document: DocumentState::NotSaved,
            base_path: None,
            base_domains: Vec::new(),
        };
        assert!(
            report
                .startup_line()
                .contains("; configuration document (not saved yet); config.yaml none; ")
        );
        assert!(report.config.base_domains_line().is_none());
        report.config.document = DocumentState::Unreadable("timed out".to_string());
        assert!(
            report
                .startup_line()
                .contains("configuration document (not read: timed out)")
        );
        let json = report.to_json();
        assert_eq!(json["config"]["document"], "unreadable");
        assert_eq!(json["config"]["document_error"], "timed out");
        assert_eq!(owned().to_json()["config"]["base_domains"][1], "docs");
        let lines = owned().block_lines();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("Configuration: configuration document (updated"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("Note: config.yaml /etc"))
        );
    }

    /// The block carries the owner row and each warning.
    #[test]
    fn the_block_names_the_owner_and_the_warnings() {
        let lines = owned().block_lines();
        assert!(lines.iter().any(|l| l.starts_with("Owner: prod-a (pid 42")));
        assert!(lines.iter().any(|l| l == "Accounts: in postgres"));
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("Warning: the accounts file"))
        );
        let json = owned().to_json();
        assert_eq!(json["owner"]["label"], "prod-a");
        assert_eq!(json["accounts"], "postgres");
    }
}

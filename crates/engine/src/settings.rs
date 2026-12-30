//! The settings registry: the single source of truth for which configuration
//! keys an agent or a user may change through `configure`, their types and
//! bounds and how each one maps onto [`GlobalConfig`].
//!
//! Nothing outside this module may match on a setting key: the ctl `configure`
//! command, the CLI `config` verbs and (in a later task) the MCP `configure`
//! tool all read [`registry`] for the key list and documentation and call
//! [`apply`], [`unset`] and [`snapshot`] to act on one.

use std::path::PathBuf;

use crystalline_core::base::{BasePath, PathProblem, PublicBase};
use crystalline_core::config::{
    Acceleration, AuthConfig, AutomationConfig, BackupSources, CaptureConfig, CiteShared,
    DatabaseBackend, DatabaseConfig, EffectiveShareIdentity, EmbeddingsConfig, EvolveConfig,
    GitHubConfig, GithubAppPresence, GlobalConfig, HttpSetting, IdentityConfig, IndexConfig,
    InvitesConfig, LoginConfig, MAX_UPDATE_MIN_AGE_HOURS, OidcConfig, RecallConfig,
    ReflectionConfig, RemoteConfig, ResponseFormat, SearchConfig, ServiceConfig, ShareIdentityMode,
    SkillsConfig, SkillsServe, UpdateConfig, WebhookConfig,
};
use crystalline_index::device::{ACCELERATION_ENV, acceleration_off_value};
use crystalline_index::{DEFAULT_RETIRED_WEIGHT, DEFAULT_SALIENCE_WEIGHT};
use crystalline_remote::{MAX_IDENTITY_NAME_BYTES, valid_identity_name};

use crate::auth_store::Role;
use crate::overlay::EnvOverlay;

/// What a credential-carrying setting renders as instead of its value:
/// whether one is configured, and nothing more. The core marker, re-exported
/// so [`crate::overlay::EnvOverlay::active_overrides`] and the config's own
/// `Debug` render a secret the same way wherever it is displayed.
pub use crystalline_core::config::SECRET_DISPLAY;

/// Whether a settings key carries a credential, so nothing may render its
/// value. Read off the registry, where [`SettingSpec::secret`] is declared
/// beside the key it belongs to: one flag makes a value invisible in
/// `config show`, the `configure` tool, `crystalline doctor` and the
/// overlay's `Debug` alike, and a key the registry does not know is not a
/// secret.
pub fn is_secret_key(key: &str) -> bool {
    registry().iter().any(|s| s.key == key && s.secret)
}

/// The default HTTP bind address: where the endpoint comes up when nothing asks
/// for another one, which since the default flip is the plain `crystalline serve`
/// case too. `crate::settings` reports it as the effective `service.http` value
/// so `config show` and the daemon cannot drift apart.
#[doc(hidden)]
pub use crystalline_core::config::DEFAULT_HTTP_ADDR;

/// An error applying, resetting or looking up a setting. The message is
/// actionable and safe to show an agent or a terminal as-is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SettingsError(String);

/// The value type of one setting, for parsing and for a future typed input
/// schema (the MCP `configure` tool).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKind {
    /// A boolean, parsed from `true` or `false`.
    Bool,
    /// An unsigned integer.
    U64,
    /// A floating-point value.
    F64,
    /// A string.
    String,
}

/// Where a setting's effective value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingSource {
    /// Never explicitly set; showing the built-in default.
    Default,
    /// Read from the config file.
    Config,
    /// Overridden by a `CRYSTALLINE_*` environment variable. Not yet emitted:
    /// this milestone only lays the enum down, the environment overlay that
    /// produces this variant lands in a later one.
    Env,
}

/// One agent-adjustable setting: its key, its documentation and the typed
/// accessors the registry-level [`apply`], [`unset`] and [`snapshot`]
/// dispatch through. Constructed only by [`registry`]; there is no public
/// constructor, so every setting is declared in exactly one place.
pub struct SettingSpec {
    /// The dotted setting key, for example `github.enabled`.
    pub key: &'static str,
    /// A one-line, user-facing description. Doubles as the future MCP
    /// `configure` tool's per-setting help.
    pub doc: &'static str,
    /// The value type, for parsing and rendering.
    pub kind: SettingKind,
    /// Whether this setting only takes effect the next time the daemon
    /// starts (a running daemon keeps reading its old value), as opposed to
    /// one a running daemon picks up immediately. Drives [`change_note`].
    pub startup_effective: bool,
    /// Whether the value is a credential. A secret setting is stored like any
    /// other, but every display of it goes through [`SettingSpec::display`]
    /// and renders [`SECRET_DISPLAY`] instead of the value: an operator learns
    /// whether one is configured, and nothing more. Declared here, beside the
    /// key, so masking is one flag rather than a hand-written `effective`
    /// per key and a matching list somewhere else.
    pub secret: bool,
    /// Whether this is an operator setting: the instance's network, its
    /// database, its sign-in, or who may read what (the two
    /// `reflection.*` reach settings). An operator key is changed only with the
    /// crystalline CLI (`crystalline config set`), `config.yaml` or its
    /// `CRYSTALLINE_*` variable. The MCP `configure` tool neither lists nor
    /// changes it, so an agent cannot open the instance up, point the index
    /// at another database or switch token checks off. Behaviour derived
    /// from an operator key (the sign-in button's label, `web_url`, the
    /// read-only banner) is not exposing it and stays as it is.
    pub operator_only: bool,
    /// Parse and validate a string value, then write it into `config`.
    apply: fn(&mut GlobalConfig, &str) -> Result<(), SettingsError>,
    /// Reset this setting to its default, removing it from `config` (and its
    /// parent block, when emptied).
    clear: fn(&mut GlobalConfig),
    /// The effective display value and whether it is explicitly set (`false`)
    /// or a default (`true`).
    effective: fn(&GlobalConfig) -> (String, bool),
}

impl SettingSpec {
    /// The value to show for this setting and whether it is a default: the
    /// effective value, masked to [`SECRET_DISPLAY`] when the setting is a
    /// secret and something is configured. The only path from a config to a
    /// rendered value, which is what makes [`SettingSpec::secret`] sufficient.
    pub fn display(&self, config: &GlobalConfig) -> (String, bool) {
        let (value, is_default) = (self.effective)(config);
        if self.secret && !value.is_empty() {
            (SECRET_DISPLAY.to_string(), is_default)
        } else {
            (value, is_default)
        }
    }

    /// The environment variable this setting maps to, mechanically derived
    /// from its key: `github.enabled` becomes `CRYSTALLINE_GITHUB_ENABLED`.
    /// Unused before the environment overlay lands; kept beside the key it
    /// derives from so the mapping is obvious at the declaration site.
    pub fn env_var(&self) -> String {
        format!("CRYSTALLINE_{}", self.key.replace('.', "_").to_uppercase())
    }
}

/// How often the daemon polls a GitHub origin when `github.poll_secs` is
/// absent, seconds. Mirrors the default documented on
/// [`crystalline_core::config::GitHubConfig::poll_secs`].
const DEFAULT_POLL_SECS: u64 = 300;

/// The lowest accepted `github.poll_secs`, seconds. Below this the poll loop
/// would hammer the GitHub API for no practical benefit.
const MIN_POLL_SECS: u64 = 60;

/// The GitHub API base url used when `github.api_url` is absent. Mirrors the
/// default documented on
/// [`crystalline_core::config::GitHubConfig::api_url`].
const DEFAULT_API_URL: &str = "https://api.github.com";

/// The registry: every setting an agent or a user may change, in display
/// order. This is the only place a setting key is declared; every consumer
/// (ctl, CLI, the future MCP tool) reads this list rather than matching keys
/// itself.
pub fn registry() -> &'static [SettingSpec] {
    &[
        SettingSpec {
            key: "domains_root",
            doc: "The default root folder new file domains are created under (default ~/.crystalline)",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_domains_root,
            clear: clear_domains_root,
            effective: domains_root_effective,
        },
        SettingSpec {
            key: "github.enabled",
            doc: "Turn GitHub team collaboration on or off",
            kind: SettingKind::Bool,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_enabled,
            clear: clear_enabled,
            effective: enabled_effective,
        },
        SettingSpec {
            key: "github.stacks",
            doc: "Stack a new proposal on the open one when sharing again, where the forge serves stacked pull requests (default true); false keeps a single proposal per domain, updated in place",
            kind: SettingKind::Bool,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_stacks,
            clear: clear_stacks,
            effective: stacks_effective,
        },
        SettingSpec {
            key: "github.share_identity",
            doc: "Whose GitHub identity shares run under: instance shares with the instance credential, which with a GitHub App is the App, named as committer, with the person as commit author; personal requires each person to link their own GitHub identity for sharing, while pulling stays on the instance credential or the App. When unset: personal with a GitHub App configured, instance without one",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_share_identity,
            clear: clear_share_identity,
            effective: share_identity_effective,
        },
        SettingSpec {
            key: "github.agent_identity",
            doc: "The crystalline account agent shares over HTTP MCP run under when share_identity is personal (unset refuses them); with a GitHub App, also the account the MCP open tier acts as on domains GitHub governs, with that account's GitHub role and never more than editor",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_agent_identity,
            clear: clear_agent_identity,
            effective: agent_identity_effective,
        },
        SettingSpec {
            key: "github.poll_secs",
            doc: "How often the daemon polls GitHub for changes, in seconds (minimum 60)",
            kind: SettingKind::U64,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_poll_secs,
            clear: clear_poll_secs,
            effective: poll_secs_effective,
        },
        SettingSpec {
            key: "github.api_url",
            doc: "The GitHub API base url, for a GitHub Enterprise Server instance",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: true,
            apply: set_api_url,
            clear: clear_api_url,
            effective: api_url_effective,
        },
        SettingSpec {
            key: "github.oauth_client_id",
            doc: "A self-hosted OAuth App client id, overriding the embedded default",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: true,
            apply: set_oauth_client_id,
            clear: clear_oauth_client_id,
            effective: oauth_client_id_effective,
        },
        SettingSpec {
            key: "service.read_only",
            doc: "Serve knowledge read-only, hiding every tool that writes (applies at the next daemon start)",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_read_only,
            clear: clear_read_only,
            effective: read_only_effective,
        },
        SettingSpec {
            key: "service.http",
            doc: "The HTTP endpoint: on at 127.0.0.1:7411 by default; false turns it off, true spells the default, or bind a host:port address; the serve --http flag wins for that one invocation when given, and a serve whose flag disagrees with this value says so at startup (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_http,
            clear: clear_http,
            effective: http_effective,
        },
        SettingSpec {
            key: "service.ui",
            doc: "Serve the embedded Fluid web UI on the HTTP endpoint (default true); false serves the API and MCP only, the shape a separate Fluid deployment fronts. Read once when the HTTP surface starts",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_ui,
            clear: clear_ui,
            effective: ui_effective,
        },
        SettingSpec {
            key: "service.api",
            doc: "Serve the JSON API under /api/v1 on the HTTP endpoint (default true); false also disables the web UI, leaving MCP and /health only. Read once when the HTTP surface starts",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_api,
            clear: clear_api,
            effective: api_effective,
        },
        SettingSpec {
            key: "service.allowed_hosts",
            doc: "Comma-separated Host header values the HTTP endpoint accepts for MCP and the JSON API (a DNS-rebinding guard, not access control); loopback and the host of service.public_url are always allowed and a single * allows any Host; the serve --allowed-host flag wins for that one invocation when given, and a serve whose flag disagrees with this value says so at startup (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_allowed_hosts,
            clear: clear_allowed_hosts,
            effective: allowed_hosts_effective,
        },
        SettingSpec {
            key: "service.public_url",
            doc: "The address people open the Fluid web UI at, for example https://knowledge.example.com or https://example.com/crystalline under a path; used verbatim as the base of every web_url the tools hand back, and as the OAuth resource identifier. A path is the prefix the whole server answers under (its segments use lower-case letters, digits, '.', '_' and '-', and the first one may not be api, assets, health, .well-known or one of the web UI's pages). Unset (default) derives the address per caller: from the request for an HTTP client, from the bound port for a local one. Set it where a proxy rewrites the Host, where the instance runs in a container, or where a separate Fluid deployment fronts an API-only daemon. An instance served over plain http on a non-loopback address still derives an https address it does not serve, so set this key there (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_service_public_url,
            clear: clear_service_public_url,
            effective: service_public_url_effective,
        },
        SettingSpec {
            key: "service.response_format",
            doc: "How list-shaped MCP tool results are encoded: toon (token-efficient, default) or json",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_response_format,
            clear: clear_response_format,
            effective: response_format_effective,
        },
        SettingSpec {
            key: "skills.serve",
            doc: "Serve agent skills over MCP: the skills tool, skill:// resources, the Skills extension (skills/list) and the onboarding and connector prompts. auto (default) serves them to every client except a stdio session spawned by a harness this machine's install receipt already onboarded with session hooks that gets the skills as files, when a live check confirmed that the harness loads them as files (Claude Code, Codex and Copilot today); true always serves them, false never does. Applies at the next daemon start",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: false,
            apply: set_skills_serve,
            clear: clear_skills_serve,
            effective: skills_serve_effective,
        },
        SettingSpec {
            key: "database.backend",
            doc: "Which storage backend serves the derived index, turso or postgres (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_database_backend,
            clear: clear_database_backend,
            effective: database_backend_effective,
        },
        SettingSpec {
            key: "database.url",
            doc: "The Postgres connection URL (or a file-path override for the embedded backend); it may carry a password, so it is always treated as a secret: whatever it holds, a file path included, is only ever shown as (set) and never echoed back (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: true,
            operator_only: true,
            apply: set_database_url,
            clear: clear_database_url,
            effective: database_url_effective,
        },
        SettingSpec {
            key: "database.schema",
            doc: "The Postgres schema every connection of this instance uses, a plain lowercase identifier (letters, digits and _, not starting with a digit, at most 63 bytes); unset means the database default. Ignored on the embedded backend. Use this setting, not URL options or a role's search_path, to separate teams on one database (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_database_schema,
            clear: clear_database_schema,
            effective: database_schema_effective,
        },
        SettingSpec {
            key: "database.iam_auth",
            doc: "Sign in to the Postgres database with an RDS IAM authentication token instead of a password (default false). The URL then names the user and no password, and needs sslmode=verify-full (or verify-ca) with sslrootcert naming the RDS CA bundle; the credentials come from the AWS default chain, for example EKS Pod Identity. Refused on the embedded backend (applies at the next daemon start)",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_database_iam_auth,
            clear: clear_database_iam_auth,
            effective: database_iam_auth_effective,
        },
        SettingSpec {
            key: "database.iam_region",
            doc: "The AWS Region the RDS IAM token is signed for, for example eu-central-1; unset reads it from the RDS endpoint in the URL, then from the AWS default chain (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_database_iam_region,
            clear: clear_database_iam_region,
            effective: database_iam_region_effective,
        },
        SettingSpec {
            key: "database.iam_host",
            doc: "The RDS endpoint the IAM token is signed for, as host or host:port, when the URL names another host or port: a custom DNS name or a tunnel; unset signs for the host and port the connection uses (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_database_iam_host,
            clear: clear_database_iam_host,
            effective: database_iam_host_effective,
        },
        SettingSpec {
            key: "embeddings.acceleration",
            doc: "Whether the local models may use a graphics card: auto (default) or off; off means the local models run on the CPU with the built-in engine, and the GPU add-on is not loaded at all; takes effect at the next daemon start",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: false,
            apply: set_acceleration,
            clear: clear_acceleration,
            effective: acceleration_effective,
        },
        SettingSpec {
            key: "search.salience_weight",
            doc: "How strongly a salient engram is lifted in hybrid ranking, 0.0 to 1.0 (default 0.15); a hit found only by meaning, not by its words, gets a smaller share; a soft prior that reorders within a relevance band and never filters",
            kind: SettingKind::F64,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_salience_weight,
            clear: clear_salience_weight,
            effective: salience_weight_effective,
        },
        SettingSpec {
            key: "search.retired_weight",
            doc: "The ranking multiplier for engrams whose status is deprecated, superseded, archived or legacy, 0.0 to 1.0 (default 0.6, 1.0 disables); a soft fade that reorders results and never filters",
            kind: SettingKind::F64,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_retired_weight,
            clear: clear_retired_weight,
            effective: retired_weight_effective,
        },
        SettingSpec {
            key: "index.files",
            doc: "Keep a generated index.md in every folder of a file domain, so the knowledge navigates statically without Crystalline (default true)",
            kind: SettingKind::Bool,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_index_files,
            clear: clear_index_files,
            effective: index_files_effective,
        },
        SettingSpec {
            key: "capture.similar",
            doc: "Attach the nearest existing engrams to every write_engram and content edit_engram receipt as a similar list with guidance to merge, supersede, link or ignore them (default true); false switches the advisory off everywhere, MCP and Fluid alike",
            kind: SettingKind::Bool,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_capture_similar,
            clear: clear_capture_similar,
            effective: capture_similar_effective,
        },
        SettingSpec {
            key: "evolve.contradictions",
            doc: "Let the daemon read the observation lines of related engrams with a local NLI model, so evolve raises V302 for a pair it reads as a possible contradiction: off (default) or full (German, English and mixed; a pair counts at a contradiction probability of 0.95 or more, and it is a question, never a verdict, because the model can be wrong; the model is about 550 MB on disk; loaded, it adds about 2.6 GB of memory on the CPU and about 1.8 GB on Apple Silicon, up to about 3.2 GB while scoring there, and the daemon unloads it after 10 to 15 idle minutes); full needs the local-embeddings build feature and downloads its model on first use",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_evolve_contradictions,
            clear: clear_evolve_contradictions,
            effective: evolve_contradictions_effective,
        },
        SettingSpec {
            key: "recall.enabled",
            doc: "Whether the per-prompt hook crystalline install wires hands the agent the engrams that may apply to each prompt (default true; it works in Claude Code and Codex, Copilot has no channel for its output yet); false keeps the hook installed but silent, without touching the harness settings file",
            kind: SettingKind::Bool,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_recall_enabled,
            clear: clear_recall_enabled,
            effective: recall_enabled_effective,
        },
        SettingSpec {
            key: "recall.limit",
            doc: "How many engrams the per-prompt hook may name at once, 1 to 5 (default 3); the rest wait for a later prompt on the same topic",
            kind: SettingKind::U64,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_recall_limit,
            clear: clear_recall_limit,
            effective: recall_limit_effective,
        },
        SettingSpec {
            key: "recall.min_score",
            doc: "The hybrid score an engram must reach before the per-prompt hook names it, 0.0 to 1.0 (default 0.69); higher keeps the hook quieter, lower names weaker matches",
            kind: SettingKind::F64,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_recall_min_score,
            clear: clear_recall_min_score,
            effective: recall_min_score_effective,
        },
        SettingSpec {
            key: "remote.deadline_ms",
            doc: "How long a call over all domains (search without domains, recent_activity, list_domains, evolve_engrams without a domain) waits for each connected server, in milliseconds, 100 to 60000 (default 3000); a server that misses it is left out of that answer and named in it",
            kind: SettingKind::U64,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_remote_deadline_ms,
            clear: clear_remote_deadline_ms,
            effective: remote_deadline_ms_effective,
        },
        SettingSpec {
            key: "identity.actor",
            doc: "Who is recorded as the writer of an engram (generated.by), for example team-bot/1.0 or human:jordi; unset means the connected client is used",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: false,
            apply: set_identity_actor,
            clear: clear_identity_actor,
            effective: identity_actor_effective,
        },
        SettingSpec {
            key: "auth.trusted_header",
            doc: "The request header a trusted reverse proxy sets to name the authenticated user, for example X-Forwarded-User; unset means no header is believed (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_trusted_header,
            clear: clear_trusted_header,
            effective: trusted_header_effective,
        },
        SettingSpec {
            key: "auth.anonymous",
            doc: "Serve requests that carry no identity at all (default false) (applies at the next daemon start)",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_anonymous,
            clear: clear_anonymous,
            effective: anonymous_effective,
        },
        SettingSpec {
            key: "auth.mcp",
            doc: "Require every MCP connection over HTTP to authenticate with a personal MCP token (issue one in Fluid under profile > Agent access); off means the legacy open HTTP tier. Unset, it is on when the HTTP endpoint binds an address other machines can reach, or a loopback address behind a reverse proxy that service.public_url names with a host that is not loopback, and off on loopback otherwise. Turning this on also serves OAuth for MCP clients wherever the UI is served, unless auth.oauth says otherwise (applies at the next daemon start)",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_mcp,
            clear: clear_mcp,
            effective: mcp_effective,
        },
        SettingSpec {
            key: "auth.oauth",
            doc: "Serve OAuth for MCP clients: the well-known metadata, dynamic client registration, authorization with a consent page and a token endpoint, so a hosted client such as Claude.ai connects without a pasted token. Unset, it follows auth.mcp: on a shared instance where agents must authenticate and the UI is served, OAuth is on. Set false to serve tokens only. Set true to insist, and fail the daemon start when auth.mcp, service.api or service.ui is off (applies at the next daemon start)",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_oauth,
            clear: clear_oauth,
            effective: oauth_effective,
        },
        SettingSpec {
            key: "auth.max_users",
            doc: "How many accounts external provisioning may mint in total - the trusted header, the forward-auth headers and single sign-on all count against it (default 100); a new invite link is refused once the accounts plus the pending links reach it, and redeeming a link that makes an account once the accounts reach it; the crystalline users CLI is never capped (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_max_users,
            clear: clear_max_users,
            effective: max_users_effective,
        },
        SettingSpec {
            key: "auth.proxy_headers",
            doc: "Trust the reverse proxy's Remote-User, Remote-Name, Remote-Email and Remote-Groups headers to name the signed-in user - ONLY safe when crystalline is unreachable except through that proxy and the proxy strips client-supplied copies of those headers (default false); an account is provisioned on first sight at the auth.oidc.default_role role, viewer when that is unset (applies at the next daemon start)",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_proxy_headers,
            clear: clear_proxy_headers,
            effective: proxy_headers_effective,
        },
        SettingSpec {
            key: "auth.oidc.issuer",
            doc: "The single sign-on provider's issuer url, the one discovery appends /.well-known/openid-configuration to, for example https://login.microsoftonline.com/<your-tenant-id>/v2.0; unset means SSO is off and only the local accounts sign in (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_oidc_issuer,
            clear: clear_oidc_issuer,
            effective: oidc_issuer_effective,
        },
        SettingSpec {
            key: "auth.oidc.client_id",
            doc: "The client id (application id) the single sign-on provider issued for this Crystalline instance (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_oidc_client_id,
            clear: clear_oidc_client_id,
            effective: oidc_client_id_effective,
        },
        SettingSpec {
            key: "auth.oidc.client_secret",
            doc: "The client secret that goes with auth.oidc.client_id; a credential, so it is only ever shown as (set) and never echoed back - prefer supplying it through CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET, which keeps it out of the config file and out of the shell history a value typed at config set lands in (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: true,
            operator_only: true,
            apply: set_oidc_client_secret,
            clear: clear_oidc_client_secret,
            effective: oidc_client_secret_effective,
        },
        SettingSpec {
            key: "auth.oidc.name",
            doc: "The single sign-on provider's display name, the label on the sign-in button; unset means the generic wording (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_oidc_name,
            clear: clear_oidc_name,
            effective: oidc_name_effective,
        },
        SettingSpec {
            key: "auth.oidc.scopes",
            doc: "The scopes requested at authorization, space separated; unset means the standard set (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_oidc_scopes,
            clear: clear_oidc_scopes,
            effective: oidc_scopes_effective,
        },
        SettingSpec {
            key: "auth.oidc.default_role",
            doc: "The role an account provisioned through single sign-on is created at: none, viewer, editor or admin; unset means viewer, the least privileged one (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_oidc_default_role,
            clear: clear_oidc_default_role,
            effective: oidc_default_role_effective,
        },
        SettingSpec {
            key: "auth.oidc.redirect_uri",
            doc: "The address the single sign-on provider sends the browser back to, used verbatim instead of the one derived from a request's Host and forwarded scheme; an absolute https url (http only on loopback) ending in /api/v1/auth/oidc/callback, under the path of service.public_url when that key has one, registered with the provider in exactly that spelling - set it where a proxy rewrites the Host, unset it to derive the address per request (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_oidc_redirect_uri,
            clear: clear_oidc_redirect_uri,
            effective: oidc_redirect_uri_effective,
        },
        SettingSpec {
            key: "auth.login.free_attempts",
            doc: "How many consecutive failed sign-ins one name may make before each further one is delayed (default 3); the count is kept per submitted name whether or not an account by that name exists, and a successful sign-in clears it (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_login_free_attempts,
            clear: clear_login_free_attempts,
            effective: login_free_attempts_effective,
        },
        SettingSpec {
            key: "auth.login.max_delay",
            doc: "How many seconds the delay on a failing name may grow to, doubling from one second, before a 429 with Retry-After is sent instead of a longer wait (default 8); 0 turns the throttle off entirely, which is why there is no separate switch (applies at the next daemon start)",
            kind: SettingKind::String,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_login_max_delay,
            clear: clear_login_max_delay,
            effective: login_max_delay_effective,
        },
        SettingSpec {
            key: "auth.invites.managers",
            doc: "Let the owner or a manager of a private domain make invite links to that domain (default false): such a link gives instance role none and a level there not above their own, and never reaches a domain whose access follows GitHub; admins make invite links whatever this says (applies at the next daemon start)",
            kind: SettingKind::Bool,
            startup_effective: true,
            secret: false,
            operator_only: true,
            apply: set_invites_managers,
            clear: clear_invites_managers,
            effective: invites_managers_effective,
        },
        SettingSpec {
            key: "automation.webhook.url",
            doc: "Where this instance posts a signed webhook when reflect or evolve work is waiting, so a runner can start; an http:// or https:// url. Unset means no webhook is sent, whatever a domain's reflect_trigger and evolve_trigger say",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: true,
            apply: set_webhook_url,
            clear: clear_webhook_url,
            effective: webhook_url_effective,
        },
        SettingSpec {
            key: "automation.webhook.secret",
            doc: "The secret the webhook body is signed with, so the receiver can check it came from this instance; a credential, so it is only ever shown as (set) and never echoed back - prefer supplying it through CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET or CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET_FILE, which keep it out of the config file",
            kind: SettingKind::String,
            startup_effective: false,
            secret: true,
            operator_only: true,
            apply: set_webhook_secret,
            clear: clear_webhook_secret,
            effective: webhook_secret_effective,
        },
        SettingSpec {
            key: "automation.evolve_threshold",
            doc: "How many mechanical maintenance findings make the evolve trigger send its webhook (default 20, minimum 1). A run is due from the first one.",
            kind: SettingKind::U64,
            startup_effective: false,
            secret: false,
            operator_only: true,
            apply: set_evolve_threshold,
            clear: clear_evolve_threshold,
            effective: evolve_threshold_effective,
        },
        SettingSpec {
            key: "update.check",
            doc: "Whether the daemon checks once a day for a newer release and says so at session start (default false); the check reads the public release feed, sends no token and never installs anything",
            kind: SettingKind::Bool,
            startup_effective: false,
            secret: false,
            operator_only: true,
            apply: set_update_check,
            clear: clear_update_check,
            effective: update_check_effective,
        },
        SettingSpec {
            key: "update.min_age_hours",
            doc: "How many hours a release must be old before the update check offers it, 0 to 720 (default 24); a young release is skipped in case it gets pulled",
            kind: SettingKind::U64,
            startup_effective: false,
            secret: false,
            operator_only: true,
            apply: set_update_min_age_hours,
            clear: clear_update_min_age_hours,
            effective: update_min_age_hours_effective,
        },
        SettingSpec {
            key: "reflection.cite_shared",
            doc: "Whether a Reflection page may cite another shared domain on this server even when some of its readers read only the Reflection (an account at knowledge none with a Reflection level): on (default) or off. off keeps the stricter rule, where every reader of the page must read the source's engrams. A private source always needs that",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: true,
            apply: set_cite_shared,
            clear: clear_cite_shared,
            effective: cite_shared_effective,
        },
        SettingSpec {
            key: "reflection.backup_sources",
            doc: "What happens to a page backed up to GitHub that cites a domain some reader of its repository may not read (a local or virtual domain, or another repository): full (default) backs it up like any other page, hold_back serves it here but leaves it out of the backup, refuse refuses the write. With full, text drawn from other domains reaches everyone who may read the page's repository, the whole internet for a public one, and so do an unattended run's thread answers and engram writes, which may draw on those domains too; switching away from full takes such a page off the branch head, but the branch history keeps it. hold_back and refuse are the stricter choices, and under both an unattended run reads no such domain",
            kind: SettingKind::String,
            startup_effective: false,
            secret: false,
            operator_only: true,
            apply: set_backup_sources,
            clear: clear_backup_sources,
            effective: backup_sources_effective,
        },
    ]
}

/// Set `key` to the string `value`, validating its type and bounds. Unknown
/// keys error with the full list of known ones.
pub fn apply(config: &mut GlobalConfig, key: &str, value: &str) -> Result<(), SettingsError> {
    let spec = find(key)?;
    (spec.apply)(config, value)
}

/// Reset `key` to its default, removing it (and an emptied parent block)
/// from the config. Unknown keys error with the full list of known ones.
pub fn unset(config: &mut GlobalConfig, key: &str) -> Result<(), SettingsError> {
    let spec = find(key)?;
    (spec.clear)(config);
    Ok(())
}

/// What MCP `configure` answers for a set or an unset of an operator key
/// ([`SettingSpec::operator_only`]). It never repeats the key's value or the
/// current setting, and one operator key refuses the whole call before any
/// key in it is applied.
pub const OPERATOR_SETTING_REFUSAL: &str = "This setting is changed only with the crystalline CLI.";

/// Whether `key` is an operator key. A key the registry does not know is not.
pub fn is_operator_key(key: &str) -> bool {
    registry().iter().any(|s| s.key == key && s.operator_only)
}

/// Whether the registry knows `key` at all.
pub fn is_known_key(key: &str) -> bool {
    registry().iter().any(|s| s.key == key)
}

/// [`snapshot`] without the operator keys: what an agent is shown by MCP
/// `configure`. The CLI keeps the full [`snapshot`].
pub fn agent_snapshot(file: &GlobalConfig, overlay: &EnvOverlay) -> Vec<SettingView> {
    snapshot(file, overlay)
        .into_iter()
        .filter(|view| !is_operator_key(&view.key))
        .collect()
}

/// An ordered snapshot for display: every registry key with its effective
/// value, its source and its doc line. `file` is the persisted config, `overlay`
/// the parsed environment overlay. The value shown is the effective one (file
/// plus overlay); the source is `Env` when a variable overrides the key,
/// otherwise `Config` or `Default` read from the file alone, so `config show`
/// tells an operator where each value actually comes from.
pub fn snapshot(file: &GlobalConfig, overlay: &EnvOverlay) -> Vec<SettingView> {
    let effective = overlay.apply(file);
    registry()
        .iter()
        .map(|spec| {
            let (value, _) = spec.display(&effective);
            let source = if overlay.overrides_key(spec.key) {
                SettingSource::Env
            } else if spec.display(file).1 {
                SettingSource::Default
            } else {
                SettingSource::Config
            };
            SettingView {
                key: spec.key.to_string(),
                value,
                source,
                doc: spec.doc.to_string(),
            }
        })
        .collect()
}

/// One setting's effective value for display: the ctl `configure show`
/// payload, a `config set`/`config unset` result and the CLI's `config show`
/// table are all built from these.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SettingView {
    /// The dotted setting key.
    pub key: String,
    /// The effective value, rendered as a string regardless of its
    /// underlying type.
    pub value: String,
    /// Where the effective value comes from.
    pub source: SettingSource,
    /// The setting's one-line documentation.
    pub doc: String,
}

/// A note to attach to a setting's display, when there is one worth
/// surfacing beyond its bare value. `key` is assumed already validated
/// against the registry; an unknown key just yields `None`.
///
/// Two kinds of note can apply, and both are joined into one clean string when
/// they do: a startup-effective setting warns that a running daemon keeps its
/// current value until the next start, and an env-overridden setting warns that
/// a saved value only takes effect once the variable is removed. So a
/// `config set` against a running daemon, or against an env-overridden key,
/// never reads as silently ignored.
pub fn change_note(key: &str, overlay: &EnvOverlay) -> Option<String> {
    let variable = std::env::var(ACCELERATION_ENV).ok();
    change_note_with(key, overlay, acceleration_off_value(variable.as_deref()))
}

/// [`change_note`] with what [`ACCELERATION_ENV`] says handed in.
fn change_note_with(key: &str, overlay: &EnvOverlay, switched_off: bool) -> Option<String> {
    let spec = find(key).ok()?;
    let mut notes: Vec<String> = Vec::new();
    if spec.startup_effective {
        notes.push(
            "this setting applies the next time the daemon starts; a running daemon keeps its current value"
                .to_string(),
        );
    }
    if overlay.overrides_key(key) {
        notes.push(format!(
            "the environment variable {} currently overrides this key; the saved value takes effect once that variable is removed",
            spec.env_var()
        ));
    }
    if switched_off && key == "embeddings.acceleration" {
        notes.push(format!(
            "the environment variable {ACCELERATION_ENV}=off is set and still wins"
        ));
    }
    if notes.is_empty() {
        None
    } else {
        Some(notes.join("; "))
    }
}

fn find(key: &str) -> Result<&'static SettingSpec, SettingsError> {
    registry()
        .iter()
        .find(|s| s.key == key)
        .ok_or_else(|| unknown_key(key))
}

fn unknown_key(key: &str) -> SettingsError {
    let known: Vec<&str> = registry().iter().map(|s| s.key).collect();
    SettingsError(format!(
        "Unknown setting {key}. Known settings: {}",
        known.join(", ")
    ))
}

/// The unknown-key error an agent gets: the same sentence as
/// `unknown_key`, listing only the keys an agent may change, so an
/// operator key's name does not reach the agent through a typo.
pub fn unknown_agent_key(key: &str) -> SettingsError {
    let known: Vec<&str> = registry()
        .iter()
        .filter(|s| !s.operator_only)
        .map(|s| s.key)
        .collect();
    SettingsError(format!(
        "Unknown setting {key}. Known settings: {}",
        known.join(", ")
    ))
}

/// Drop the `github` block entirely once every field in it has been cleared,
/// so an unset config round-trips to exactly the pre-feature shape (no empty
/// `github: {}` line).
fn drop_github_if_empty(config: &mut GlobalConfig) {
    if config.github.as_ref() == Some(&GitHubConfig::default()) {
        config.github = None;
    }
}

/// Drop the `service` block entirely once every field in it has been
/// cleared, so an unset config round-trips to exactly the pre-feature shape
/// (no empty `service: {}` line).
fn drop_service_if_empty(config: &mut GlobalConfig) {
    if config.service.as_ref() == Some(&ServiceConfig::default()) {
        config.service = None;
    }
}

/// Drop the `database` block entirely once every field in it has been
/// cleared, so an unset config round-trips to exactly the pre-feature shape
/// (no empty `database: {}` line).
fn drop_database_if_empty(config: &mut GlobalConfig) {
    if config.database.as_ref() == Some(&DatabaseConfig::default()) {
        config.database = None;
    }
}

/// Drop the `skills` block entirely once every field in it has been cleared,
/// so an unset config round-trips to exactly the pre-feature shape (no empty
/// `skills: {}` line).
fn drop_reflection_if_empty(config: &mut GlobalConfig) {
    if config.reflection.as_ref() == Some(&ReflectionConfig::default()) {
        config.reflection = None;
    }
}

fn drop_skills_if_empty(config: &mut GlobalConfig) {
    if config.skills.as_ref() == Some(&SkillsConfig::default()) {
        config.skills = None;
    }
}

/// Drop the `search` block entirely once every field in it has been cleared,
/// so an unset config round-trips to exactly the pre-feature shape (no empty
/// `search: {}` line).
fn drop_search_if_empty(config: &mut GlobalConfig) {
    if config.search.as_ref() == Some(&SearchConfig::default()) {
        config.search = None;
    }
}

/// Drop the `index` block entirely once every field in it has been cleared,
/// so an unset config round-trips to exactly the pre-feature shape (no empty
/// `index: {}` line).
fn drop_index_if_empty(config: &mut GlobalConfig) {
    if config.index.as_ref() == Some(&IndexConfig::default()) {
        config.index = None;
    }
}

/// Drop the `capture` block once every field in it has been cleared, so an
/// unset config round-trips to exactly the pre-feature shape (no empty
/// `capture: {}` line).
fn drop_capture_if_empty(config: &mut GlobalConfig) {
    if config.capture.as_ref() == Some(&CaptureConfig::default()) {
        config.capture = None;
    }
}

/// Drop the `evolve` block once every field in it has been cleared, so an
/// unset config round-trips to exactly the pre-feature shape.
fn drop_evolve_if_empty(config: &mut GlobalConfig) {
    if config.evolve.as_ref() == Some(&EvolveConfig::default()) {
        config.evolve = None;
    }
}

/// Drop the `recall` block once every field in it has been cleared, so an
/// unset config round-trips to exactly the pre-feature shape (no empty
/// `recall: {}` line).
fn drop_recall_if_empty(config: &mut GlobalConfig) {
    if config.recall.as_ref() == Some(&RecallConfig::default()) {
        config.recall = None;
    }
}

/// Drop the `remote` block entirely once every field in it has been cleared,
/// so an unset config round-trips to exactly the pre-feature shape.
fn drop_remote_if_empty(config: &mut GlobalConfig) {
    if config.remote.as_ref() == Some(&RemoteConfig::default()) {
        config.remote = None;
    }
}

/// Drop the `identity` block entirely once every field in it has been cleared,
/// so an unset config round-trips to exactly the pre-feature shape (no empty
/// `identity: {}` line).
fn drop_identity_if_empty(config: &mut GlobalConfig) {
    if config.identity.as_ref() == Some(&IdentityConfig::default()) {
        config.identity = None;
    }
}

/// Drop the `auth` block entirely once every field in it has been cleared, so
/// an unset config round-trips to exactly the pre-feature shape (no empty
/// `auth: {}` line).
fn drop_auth_if_empty(config: &mut GlobalConfig) {
    if config.auth.as_ref() == Some(&AuthConfig::default()) {
        config.auth = None;
    }
}

// --- github.enabled ----------------------------------------------------------

fn set_enabled(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "github.enabled must be true or false, got '{value}'"
        ))
    })?;
    config
        .github
        .get_or_insert_with(GitHubConfig::default)
        .enabled = Some(parsed);
    Ok(())
}

fn clear_enabled(config: &mut GlobalConfig) {
    if let Some(g) = config.github.as_mut() {
        g.enabled = None;
    }
    drop_github_if_empty(config);
}

fn enabled_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.github.as_ref().and_then(|g| g.enabled).is_none();
    (config.github_enabled().to_string(), is_default)
}

// --- github.stacks ------------------------------------------------------------

fn set_stacks(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "github.stacks must be true or false, got '{value}'"
        ))
    })?;
    config
        .github
        .get_or_insert_with(GitHubConfig::default)
        .stacks = Some(parsed);
    Ok(())
}

fn clear_stacks(config: &mut GlobalConfig) {
    if let Some(g) = config.github.as_mut() {
        g.stacks = None;
    }
    drop_github_if_empty(config);
}

/// Unlike every other GitHub toggle this one defaults ON, so the effective
/// value an unset key shows is `true`.
fn stacks_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.github.as_ref().and_then(|g| g.stacks).is_none();
    (config.github_stacks().to_string(), is_default)
}

// --- github.share_identity ----------------------------------------------------

/// The strict half of the share-identity pair. Only the two words this
/// registry knows are ever stored, so
/// [`GlobalConfig::github_share_identity_setting`] - which tolerates anything else by
/// reading it as `instance`, because a config file is hand-editable - always
/// reads back exactly what was set here.
fn set_share_identity(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let mode = match value.trim() {
        "instance" => ShareIdentityMode::Instance,
        "personal" => ShareIdentityMode::Personal,
        _ => {
            return Err(SettingsError(format!(
                "github.share_identity must be instance or personal, got '{value}'"
            )));
        }
    };
    config
        .github
        .get_or_insert_with(GitHubConfig::default)
        .share_identity = Some(mode.as_str().to_string());
    Ok(())
}

fn clear_share_identity(config: &mut GlobalConfig) {
    if let Some(g) = config.github.as_mut() {
        g.share_identity = None;
    }
    drop_github_if_empty(config);
}

/// What a config alone can say: the key, or with no key the answer for an
/// instance with no GitHub App. A config cannot know about the App, so a caller
/// that can ([`with_effective_share_identity`]) puts the mode in effect on the
/// row.
fn share_identity_effective(config: &GlobalConfig) -> (String, bool) {
    let setting = config.github_share_identity_setting();
    let effective = EffectiveShareIdentity::resolve(setting, GithubAppPresence::None);
    (effective.mode.as_str().to_string(), setting.is_none())
}

/// Puts the mode in effect on a `github.share_identity` row that comes from the
/// default. A row whose value was set says that value already.
pub fn with_effective_share_identity(
    mut views: Vec<SettingView>,
    effective: EffectiveShareIdentity,
) -> Vec<SettingView> {
    for view in &mut views {
        if view.key == "github.share_identity" && view.source == SettingSource::Default {
            // A default that would depend on an App sealed in the database
            // was not checked, and is said so instead of naming a mode.
            view.value = if effective.is_checked() {
                effective.mode.as_str().to_string()
            } else {
                effective.reason_text().to_string()
            };
        }
    }
    views
}

/// Puts the value a running daemon derived on the `auth.mcp` and `auth.oauth`
/// rows that come from the default. An unset `auth.mcp` follows the address
/// the HTTP endpoint binds, and a daemon may bind another address than the
/// configuration names (`serve --http`), so a default row is resolved from
/// `http`, the address it actually binds, and not from the configured one.
/// `effective` is the effective configuration the rows were drawn from. A row
/// whose value was set (in the file or the environment) says that value
/// already, as every other startup setting does.
pub fn with_bound_http(
    mut views: Vec<SettingView>,
    effective: &GlobalConfig,
    http: Option<&str>,
) -> Vec<SettingView> {
    let mcp = crystalline_core::config::McpAuth::resolve_published(
        effective.auth_mcp_setting(),
        http,
        effective.service_public_url(),
    );
    for view in &mut views {
        if view.source != SettingSource::Default {
            continue;
        }
        match view.key.as_str() {
            "auth.mcp" => view.value = mcp.on.to_string(),
            "auth.oauth" => view.value = mcp.oauth(effective).to_string(),
            _ => {}
        }
    }
    views
}

// --- github.agent_identity ----------------------------------------------------

/// The value names a Crystalline account whose credential the token store
/// addresses by name, so it is held to that store's own predicate -
/// [`valid_identity_name`], the allowlist `[a-z0-9._-]` up to
/// [`MAX_IDENTITY_NAME_BYTES`] - rather than to "anything without whitespace",
/// and by CALLING it rather than mirroring it: a mirror would drift, and the
/// drift would show up as a setting that saves and then cannot be resolved. An
/// empty value clears the setting instead of storing a name nothing can
/// resolve: the REST admin API sets without an unset verb, so the empty string
/// has to be the way back there (`configure` also carries Unset;
/// `set_allowed_hosts` is the same trade).
fn set_agent_identity(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        clear_agent_identity(config);
        return Ok(());
    }
    if !valid_identity_name(trimmed) {
        return Err(SettingsError(format!(
            "github.agent_identity must be a crystalline account name of at most {MAX_IDENTITY_NAME_BYTES} bytes, drawn from lowercase letters, digits, '.', '_' and '-'"
        )));
    }
    config
        .github
        .get_or_insert_with(GitHubConfig::default)
        .agent_identity = Some(trimmed.to_string());
    Ok(())
}

fn clear_agent_identity(config: &mut GlobalConfig) {
    if let Some(g) = config.github.as_mut() {
        g.agent_identity = None;
    }
    drop_github_if_empty(config);
}

fn agent_identity_effective(config: &GlobalConfig) -> (String, bool) {
    match config.github_agent_identity() {
        Some(name) => (name.to_string(), false),
        None => (String::new(), true),
    }
}

// --- github.poll_secs ----------------------------------------------------------

fn set_poll_secs(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: u64 = value.parse().map_err(|_| {
        SettingsError(format!(
            "github.poll_secs must be a whole number of seconds, got '{value}'"
        ))
    })?;
    if parsed < MIN_POLL_SECS {
        return Err(SettingsError(format!(
            "github.poll_secs must be at least {MIN_POLL_SECS} seconds, got {parsed}"
        )));
    }
    config
        .github
        .get_or_insert_with(GitHubConfig::default)
        .poll_secs = Some(parsed);
    Ok(())
}

fn clear_poll_secs(config: &mut GlobalConfig) {
    if let Some(g) = config.github.as_mut() {
        g.poll_secs = None;
    }
    drop_github_if_empty(config);
}

fn poll_secs_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.github.as_ref().and_then(|g| g.poll_secs);
    (
        stored.unwrap_or(DEFAULT_POLL_SECS).to_string(),
        stored.is_none(),
    )
}

// --- github.api_url ----------------------------------------------------------

fn set_api_url(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"));
    match rest {
        Some(host_and_path)
            if !host_and_path.trim().is_empty() && !host_and_path.contains(char::is_whitespace) =>
        {
            config
                .github
                .get_or_insert_with(GitHubConfig::default)
                .api_url = Some(trimmed.to_string());
            Ok(())
        }
        _ => Err(SettingsError(format!(
            "github.api_url must be a http:// or https:// url, got '{value}'"
        ))),
    }
}

fn clear_api_url(config: &mut GlobalConfig) {
    if let Some(g) = config.github.as_mut() {
        g.api_url = None;
    }
    drop_github_if_empty(config);
}

fn api_url_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.github.as_ref().and_then(|g| g.api_url.clone());
    let is_default = stored.is_none();
    (
        stored.unwrap_or_else(|| DEFAULT_API_URL.to_string()),
        is_default,
    )
}

// --- github.oauth_client_id ---------------------------------------------------

fn set_oauth_client_id(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SettingsError(
            "github.oauth_client_id must not be empty".to_string(),
        ));
    }
    config
        .github
        .get_or_insert_with(GitHubConfig::default)
        .oauth_client_id = Some(trimmed.to_string());
    Ok(())
}

fn clear_oauth_client_id(config: &mut GlobalConfig) {
    if let Some(g) = config.github.as_mut() {
        g.oauth_client_id = None;
    }
    drop_github_if_empty(config);
}

fn oauth_client_id_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config
        .github
        .as_ref()
        .and_then(|g| g.oauth_client_id.clone());
    let is_default = stored.is_none();
    // The effective default is the client id baked into the binary, not
    // "nothing": sign-ins work out of the box and the snapshot says so.
    (
        stored.unwrap_or_else(|| crystalline_remote::GITHUB_CLIENT_ID.to_string()),
        is_default,
    )
}

// --- service.read_only ---------------------------------------------------------

fn set_read_only(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "service.read_only must be true or false, got '{value}'"
        ))
    })?;
    config
        .service
        .get_or_insert_with(ServiceConfig::default)
        .read_only = Some(parsed);
    Ok(())
}

fn clear_read_only(config: &mut GlobalConfig) {
    if let Some(s) = config.service.as_mut() {
        s.read_only = None;
    }
    drop_service_if_empty(config);
}

fn read_only_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.service.as_ref().and_then(|s| s.read_only).is_none();
    (config.read_only().to_string(), is_default)
}

// --- service.http ----------------------------------------------------------

fn set_http(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let invalid = || {
        SettingsError(format!(
            "service.http must be true, false or a host:port address, got '{value}'"
        ))
    };
    if value.is_empty() || value.contains(char::is_whitespace) {
        return Err(invalid());
    }
    let setting = match value {
        "true" => HttpSetting::Enabled(true),
        "false" => HttpSetting::Enabled(false),
        addr if addr.contains(':') => HttpSetting::Address(addr.to_string()),
        _ => return Err(invalid()),
    };
    config
        .service
        .get_or_insert_with(ServiceConfig::default)
        .http = Some(setting);
    Ok(())
}

fn clear_http(config: &mut GlobalConfig) {
    if let Some(s) = config.service.as_mut() {
        s.http = None;
    }
    drop_service_if_empty(config);
}

/// The effective value is what the daemon will actually do, so an unset setting
/// reports the loopback address the endpoint now opens by default rather than
/// the old `false`. It is still the default (nobody set it), which is what the
/// second element says. `true` reports that same address for the same reason:
/// it is a spelling of the default bind, not a different one, and reporting the
/// word back would leave a reader guessing which address it means.
fn http_effective(config: &GlobalConfig) -> (String, bool) {
    match config.service.as_ref().and_then(|s| s.http.as_ref()) {
        Some(HttpSetting::Enabled(true)) => (DEFAULT_HTTP_ADDR.to_string(), false),
        Some(HttpSetting::Enabled(false)) => ("false".to_string(), false),
        Some(HttpSetting::Address(a)) => (a.clone(), false),
        None => (DEFAULT_HTTP_ADDR.to_string(), true),
    }
}

// --- service.ui ------------------------------------------------------------

fn set_ui(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value
        .parse()
        .map_err(|_| SettingsError(format!("service.ui must be true or false, got '{value}'")))?;
    config.service.get_or_insert_with(ServiceConfig::default).ui = Some(parsed);
    Ok(())
}

fn clear_ui(config: &mut GlobalConfig) {
    if let Some(s) = config.service.as_mut() {
        s.ui = None;
    }
    drop_service_if_empty(config);
}

/// The effective value is [`GlobalConfig::ui_enabled`], so an operator who
/// turned the API off sees the UI reported off too - the coupling is visible in
/// `config show` rather than only at startup. `is_default` still tracks the
/// `service.ui` key alone: the value shown may come from `service.api`, but the
/// source of this row is whether this key was set.
fn ui_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.service.as_ref().and_then(|s| s.ui).is_none();
    (config.ui_enabled().to_string(), is_default)
}

// --- service.api -----------------------------------------------------------

fn set_api(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value
        .parse()
        .map_err(|_| SettingsError(format!("service.api must be true or false, got '{value}'")))?;
    config
        .service
        .get_or_insert_with(ServiceConfig::default)
        .api = Some(parsed);
    Ok(())
}

fn clear_api(config: &mut GlobalConfig) {
    if let Some(s) = config.service.as_mut() {
        s.api = None;
    }
    drop_service_if_empty(config);
}

fn api_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.service.as_ref().and_then(|s| s.api).is_none();
    (config.api_enabled().to_string(), is_default)
}

// --- service.allowed_hosts -------------------------------------------------

/// Split a comma-separated Host list into trimmed, non-empty entries. Shared by
/// the settings apply path and the daemon's flag resolver so both normalize the
/// same way.
#[doc(hidden)]
pub fn parse_allowed_hosts(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn set_allowed_hosts(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let hosts = parse_allowed_hosts(value);
    if let Some(bad) = hosts.iter().find(|h| h.contains(char::is_whitespace)) {
        return Err(SettingsError(format!(
            "service.allowed_hosts entries must not contain whitespace, got '{bad}'"
        )));
    }
    // An empty list means "no extra hosts": clear the setting (and drop the
    // service block if it is now empty) rather than persist an empty vec.
    if hosts.is_empty() {
        clear_allowed_hosts(config);
        return Ok(());
    }
    config
        .service
        .get_or_insert_with(ServiceConfig::default)
        .allowed_hosts = Some(hosts);
    Ok(())
}

fn clear_allowed_hosts(config: &mut GlobalConfig) {
    if let Some(s) = config.service.as_mut() {
        s.allowed_hosts = None;
    }
    drop_service_if_empty(config);
}

fn allowed_hosts_effective(config: &GlobalConfig) -> (String, bool) {
    match config
        .service
        .as_ref()
        .and_then(|s| s.allowed_hosts.as_ref())
    {
        Some(hosts) if !hosts.is_empty() => (hosts.join(","), false),
        _ => (String::new(), true),
    }
}

// --- service.public_url --------------------------------------------------------

/// The key, spelled once so every message about it reads the same.
pub const PUBLIC_URL_KEY: &str = "service.public_url";

/// Why `value` cannot be the address people open the web UI at, or `None`
/// when it can. One function for both arrivals of the key - the registry and
/// the environment overlay - so the two cannot drift.
pub fn service_public_url_problem(value: &str) -> Option<String> {
    let key = PUBLIC_URL_KEY;
    let Ok(url) = url::Url::parse(value.trim()) else {
        return Some(format!(
            "{key} must be an absolute url, for example https://knowledge.example.com, got '{value}'"
        ));
    };
    if !matches!(url.scheme(), "http" | "https") {
        return Some(format!(
            "{key} must be an http or https url; a browser opens nothing else"
        ));
    }
    let Some(host) = url.host() else {
        return Some(format!(
            "{key} must name the host people reach this instance at"
        ));
    };
    let unspecified = match host {
        url::Host::Ipv4(ip) => ip.is_unspecified(),
        url::Host::Ipv6(ip) => ip.is_unspecified(),
        url::Host::Domain(_) => false,
    };
    if unspecified {
        return Some(format!(
            "{key} must be an address a browser can open: 0.0.0.0 and :: are bind wildcards, not addresses - name the host people reach this instance at"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Some(format!("{key} must carry no user name or password"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Some(format!(
            "{key} must carry no query and no fragment, got '{value}'"
        ));
    }
    if let Err(problem) = BasePath::of_url(value) {
        return Some(format!("{key} cannot be '{value}': {}", problem.sentence()));
    }
    None
}

/// The one sentence said about a `service.public_url` that cannot be the
/// address people open the web UI at, or `None` when the value can.
///
/// Writing the key through `configure` or `config set` is refused outright,
/// because somebody is standing there to read the refusal. A value that
/// arrives with no one watching - an environment variable in a compose file, a
/// hand-edited `config.yaml` - is dropped with this line instead, and the
/// address falls back to being derived per caller: an address a browser opens
/// is not worth refusing to start a daemon over, and a container whose
/// operator copied the bind into this key would otherwise never come up.
pub fn unusable_public_url_warning(value: &str) -> Option<String> {
    service_public_url_problem(value).map(|problem| {
        format!(
            "{problem}; ignoring '{value}', so the address people open Fluid at is derived per caller instead"
        )
    })
}

/// The stored spelling of a value the validator accepted: the origin in its
/// ascii spelling (lower-case host, default port dropped) plus the path with
/// one trailing slash taken off.
fn canonical_public_url(value: &str) -> String {
    PublicBase::parse(value.trim())
        .expect("validated above")
        .to_string()
}

/// `service.public_url` as a base, or `None` where it is unset or cannot be
/// one. The one reader every surface asks: the daemon's strip layer, the
/// cookie path, the OAuth resource and the served `<base href>`.
pub fn public_base(config: &GlobalConfig) -> Option<PublicBase> {
    config
        .service_public_url()
        .filter(|value| service_public_url_problem(value).is_none())
        .and_then(|value| PublicBase::parse(value).ok())
}

/// The base path this instance is served under: the path of
/// `service.public_url`, or the root. Without `public_url` there is no
/// prefix: the daemon cannot guess one from a request.
pub fn base_path(config: &GlobalConfig) -> BasePath {
    public_base(config)
        .map(|base| base.path().clone())
        .unwrap_or_default()
}

/// Canonicalise a `service.public_url` that came straight from the config
/// file, which no setter has seen, the same way `set_service_public_url`
/// does, so every reader compares the same spelling whichever layer the
/// value arrived through; drop it instead when the validator refuses it, so
/// an unusable value never reaches a reader. An environment-sourced value is
/// already canonical by the time `apply` calls this (it went through
/// `set_service_public_url` in the loop above), so re-running the same
/// canonicalisation on it here is a no-op. Silent: the line is said once,
/// where the value arrived, rather than on every re-read of the effective
/// config.
pub fn drop_unusable_public_url(config: &mut GlobalConfig) {
    let Some(value) = config.service_public_url().map(str::to_string) else {
        return;
    };
    match service_public_url_problem(&value) {
        Some(_) => clear_service_public_url(config),
        None => {
            let canonical = canonical_public_url(&value);
            config
                .service
                .get_or_insert_with(ServiceConfig::default)
                .public_url = Some(canonical);
        }
    }
}

fn set_service_public_url(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    if let Some(problem) = service_public_url_problem(value) {
        return Err(SettingsError(problem));
    }
    // Stored as its origin plus its path: the trailing slash gone, the host in
    // its ascii spelling, a default port dropped - the one spelling every
    // reader of the key compares, the same way the OAuth identifier is stored.
    let canonical = canonical_public_url(value);
    config
        .service
        .get_or_insert_with(ServiceConfig::default)
        .public_url = Some(canonical);
    Ok(())
}

fn clear_service_public_url(config: &mut GlobalConfig) {
    if let Some(s) = config.service.as_mut() {
        s.public_url = None;
    }
    drop_service_if_empty(config);
}

fn service_public_url_effective(config: &GlobalConfig) -> (String, bool) {
    match config.service_public_url() {
        Some(url) => (url.to_string(), false),
        None => (String::new(), true),
    }
}

// --- skills.serve -------------------------------------------------------------

/// Accepts the tri-state `auto`, `true` and `false`. The two booleans are the
/// setting's own spelling rather than a compatibility shim, so a config, a
/// `configure set` call and `CRYSTALLINE_SKILLS_SERVE` written before the
/// setting grew its third value all keep working unchanged.
fn set_skills_serve(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed = SkillsServe::parse(value.trim()).ok_or_else(|| {
        SettingsError(format!(
            "skills.serve must be auto, true or false, got '{value}'"
        ))
    })?;
    config
        .skills
        .get_or_insert_with(SkillsConfig::default)
        .serve = Some(parsed);
    Ok(())
}

fn clear_skills_serve(config: &mut GlobalConfig) {
    if let Some(s) = config.skills.as_mut() {
        s.serve = None;
    }
    drop_skills_if_empty(config);
}

fn skills_serve_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.skills.as_ref().and_then(|s| s.serve).is_none();
    (config.skills_serve().as_str().to_string(), is_default)
}

// --- reflection.cite_shared and reflection.backup_sources --------------------

fn set_cite_shared(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed = CiteShared::parse(value.trim()).ok_or_else(|| {
        SettingsError(format!(
            "reflection.cite_shared must be on or off, got '{value}'"
        ))
    })?;
    config
        .reflection
        .get_or_insert_with(ReflectionConfig::default)
        .cite_shared = Some(parsed);
    Ok(())
}

fn clear_cite_shared(config: &mut GlobalConfig) {
    if let Some(r) = config.reflection.as_mut() {
        r.cite_shared = None;
    }
    drop_reflection_if_empty(config);
}

fn cite_shared_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config
        .reflection
        .as_ref()
        .and_then(|r| r.cite_shared)
        .is_none();
    (
        config.reflection_cite_shared().as_str().to_string(),
        is_default,
    )
}

fn set_backup_sources(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed = BackupSources::parse(value.trim()).ok_or_else(|| {
        SettingsError(format!(
            "reflection.backup_sources must be full, hold_back or refuse, got '{value}'"
        ))
    })?;
    config
        .reflection
        .get_or_insert_with(ReflectionConfig::default)
        .backup_sources = Some(parsed);
    Ok(())
}

fn clear_backup_sources(config: &mut GlobalConfig) {
    if let Some(r) = config.reflection.as_mut() {
        r.backup_sources = None;
    }
    drop_reflection_if_empty(config);
}

fn backup_sources_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config
        .reflection
        .as_ref()
        .and_then(|r| r.backup_sources)
        .is_none();
    (
        config.reflection_backup_sources().as_str().to_string(),
        is_default,
    )
}

// --- embeddings.acceleration -------------------------------------------------

/// The block a configuration without one stands for.
fn bare_embeddings() -> EmbeddingsConfig {
    EmbeddingsConfig {
        provider: "local".to_string(),
        model: String::new(),
        endpoint: None,
        api_key_env: None,
        region: None,
        dimensions: None,
        background_requests_per_minute: None,
        acceleration: None,
    }
}

fn set_acceleration(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed = Acceleration::parse(value).ok_or_else(|| {
        SettingsError(format!(
            "embeddings.acceleration must be auto or off, got '{value}'"
        ))
    })?;
    config
        .embeddings
        .get_or_insert_with(bare_embeddings)
        .acceleration = Some(parsed);
    Ok(())
}

/// Takes the key alone. A block it leaves behind stays, because it may be one
/// somebody wrote, and variables land on it.
fn clear_acceleration(config: &mut GlobalConfig) {
    if let Some(e) = config.embeddings.as_mut() {
        e.acceleration = None;
    }
}

fn acceleration_effective(config: &GlobalConfig) -> (String, bool) {
    let chosen = config.embeddings.as_ref().and_then(|e| e.acceleration);
    (
        chosen.unwrap_or_default().as_str().to_string(),
        chosen.is_none(),
    )
}

// --- service.response_format ------------------------------------------------

fn set_response_format(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed = match value {
        "toon" => ResponseFormat::Toon,
        "json" => ResponseFormat::Json,
        _ => {
            return Err(SettingsError(format!(
                "service.response_format must be toon or json, got '{value}'"
            )));
        }
    };
    config
        .service
        .get_or_insert_with(ServiceConfig::default)
        .response_format = Some(parsed);
    Ok(())
}

fn clear_response_format(config: &mut GlobalConfig) {
    if let Some(s) = config.service.as_mut() {
        s.response_format = None;
    }
    drop_service_if_empty(config);
}

fn response_format_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.service.as_ref().and_then(|s| s.response_format);
    let value = match stored.unwrap_or_default() {
        ResponseFormat::Toon => "toon",
        ResponseFormat::Json => "json",
    };
    (value.to_string(), stored.is_none())
}

// --- database.backend ----------------------------------------------------------

fn set_database_backend(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let backend = match value {
        "turso" => DatabaseBackend::Turso,
        "postgres" => DatabaseBackend::Postgres,
        _ => {
            return Err(SettingsError(format!(
                "database.backend must be turso or postgres, got '{value}'"
            )));
        }
    };
    // Combined backend+url validation stays at store-factory time (see
    // `DatabaseConfig::validate`); a per-key `config set` never rejects a
    // backend on its own, even one that leaves the pair momentarily invalid.
    config
        .database
        .get_or_insert_with(DatabaseConfig::default)
        .backend = backend;
    Ok(())
}

fn clear_database_backend(config: &mut GlobalConfig) {
    if let Some(d) = config.database.as_mut() {
        d.backend = DatabaseBackend::default();
    }
    drop_database_if_empty(config);
}

fn database_backend_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.database.is_none();
    let backend = match config.database().backend {
        DatabaseBackend::Turso => "turso",
        DatabaseBackend::Postgres => "postgres",
    };
    (backend.to_string(), is_default)
}

// --- database.url ----------------------------------------------------------

fn set_database_url(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    if value.trim().is_empty() {
        return Err(SettingsError("database.url must not be empty".to_string()));
    }
    config
        .database
        .get_or_insert_with(DatabaseConfig::default)
        .url = Some(value.to_string());
    Ok(())
}

fn clear_database_url(config: &mut GlobalConfig) {
    if let Some(d) = config.database.as_mut() {
        d.url = None;
    }
    drop_database_if_empty(config);
}

fn database_url_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.database.as_ref().and_then(|d| d.url.clone());
    let is_default = stored.is_none();
    (stored.unwrap_or_default(), is_default)
}

// --- database.schema ---------------------------------------------------------

fn set_database_schema(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    crystalline_core::config::validate_schema_name(value)
        .map_err(|e| SettingsError(format!("database.schema: {e}")))?;
    config
        .database
        .get_or_insert_with(DatabaseConfig::default)
        .schema = Some(value.to_string());
    Ok(())
}

fn clear_database_schema(config: &mut GlobalConfig) {
    if let Some(d) = config.database.as_mut() {
        d.schema = None;
    }
    drop_database_if_empty(config);
}

fn database_schema_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.database.as_ref().and_then(|d| d.schema.clone());
    let is_default = stored.is_none();
    (stored.unwrap_or_default(), is_default)
}

// --- database.iam_auth -------------------------------------------------------

fn set_database_iam_auth(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "database.iam_auth must be true or false, got '{value}'"
        ))
    })?;
    config
        .database
        .get_or_insert_with(DatabaseConfig::default)
        .iam_auth = Some(parsed);
    Ok(())
}

fn clear_database_iam_auth(config: &mut GlobalConfig) {
    if let Some(d) = config.database.as_mut() {
        d.iam_auth = None;
    }
    drop_database_if_empty(config);
}

fn database_iam_auth_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.database.as_ref().and_then(|d| d.iam_auth);
    (stored.unwrap_or(false).to_string(), stored.is_none())
}

// --- database.iam_region -----------------------------------------------------

fn set_database_iam_region(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let region = value.trim();
    let shaped = !region.is_empty()
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !shaped {
        return Err(SettingsError(format!(
            "database.iam_region must be an AWS Region such as eu-central-1, got '{value}'"
        )));
    }
    config
        .database
        .get_or_insert_with(DatabaseConfig::default)
        .iam_region = Some(region.to_string());
    Ok(())
}

fn clear_database_iam_region(config: &mut GlobalConfig) {
    if let Some(d) = config.database.as_mut() {
        d.iam_region = None;
    }
    drop_database_if_empty(config);
}

fn database_iam_region_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.database.as_ref().and_then(|d| d.iam_region.clone());
    let is_default = stored.is_none();
    (stored.unwrap_or_default(), is_default)
}

// --- database.iam_host -------------------------------------------------------

fn set_database_iam_host(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    crystalline_core::config::validate_iam_host(value)
        .map_err(|e| SettingsError(format!("database.iam_host: {e}")))?;
    config
        .database
        .get_or_insert_with(DatabaseConfig::default)
        .iam_host = Some(value.to_string());
    Ok(())
}

fn clear_database_iam_host(config: &mut GlobalConfig) {
    if let Some(d) = config.database.as_mut() {
        d.iam_host = None;
    }
    drop_database_if_empty(config);
}

fn database_iam_host_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.database.as_ref().and_then(|d| d.iam_host.clone());
    let is_default = stored.is_none();
    (stored.unwrap_or_default(), is_default)
}

// --- search.salience_weight --------------------------------------------------

fn set_salience_weight(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let w: f64 = value.parse().map_err(|_| {
        SettingsError(format!(
            "search.salience_weight must be a number, got '{value}'"
        ))
    })?;
    if !(0.0..=1.0).contains(&w) {
        return Err(SettingsError(format!(
            "search.salience_weight must be between 0.0 and 1.0, got {w}"
        )));
    }
    config
        .search
        .get_or_insert_with(SearchConfig::default)
        .salience_weight = Some(w);
    Ok(())
}

fn clear_salience_weight(config: &mut GlobalConfig) {
    if let Some(s) = config.search.as_mut() {
        s.salience_weight = None;
    }
    drop_search_if_empty(config);
}

fn salience_weight_effective(config: &GlobalConfig) -> (String, bool) {
    match config.salience_weight() {
        Some(w) => (format!("{w}"), false),
        None => (DEFAULT_SALIENCE_WEIGHT.to_string(), true),
    }
}

// --- search.retired_weight ----------------------------------------------------

fn set_retired_weight(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let w: f64 = value.parse().map_err(|_| {
        SettingsError(format!(
            "search.retired_weight must be a number, got '{value}'"
        ))
    })?;
    if !(0.0..=1.0).contains(&w) {
        return Err(SettingsError(format!(
            "search.retired_weight must be between 0.0 and 1.0, got {w}"
        )));
    }
    config
        .search
        .get_or_insert_with(SearchConfig::default)
        .retired_weight = Some(w);
    Ok(())
}

fn clear_retired_weight(config: &mut GlobalConfig) {
    if let Some(s) = config.search.as_mut() {
        s.retired_weight = None;
    }
    drop_search_if_empty(config);
}

fn retired_weight_effective(config: &GlobalConfig) -> (String, bool) {
    match config.retired_weight() {
        Some(w) => (format!("{w}"), false),
        None => (DEFAULT_RETIRED_WEIGHT.to_string(), true),
    }
}

// --- index.files ---------------------------------------------------------------

fn set_index_files(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value
        .parse()
        .map_err(|_| SettingsError(format!("index.files must be true or false, got '{value}'")))?;
    config.index.get_or_insert_with(IndexConfig::default).files = Some(parsed);
    Ok(())
}

fn clear_index_files(config: &mut GlobalConfig) {
    if let Some(i) = config.index.as_mut() {
        i.files = None;
    }
    drop_index_if_empty(config);
}

fn index_files_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.index.as_ref().and_then(|i| i.files).is_none();
    (config.index_files().to_string(), is_default)
}

// --- capture.similar --------------------------------------------------------

fn set_capture_similar(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "capture.similar must be true or false, got '{value}'"
        ))
    })?;
    config
        .capture
        .get_or_insert_with(CaptureConfig::default)
        .similar = Some(parsed);
    Ok(())
}

fn clear_capture_similar(config: &mut GlobalConfig) {
    if let Some(c) = config.capture.as_mut() {
        c.similar = None;
    }
    drop_capture_if_empty(config);
}

fn capture_similar_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.capture.as_ref().and_then(|c| c.similar).is_none();
    (config.capture_similar().to_string(), is_default)
}

// --- evolve.contradictions ---------------------------------------------------

fn set_evolve_contradictions(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed = value.trim().to_ascii_lowercase();
    if !crystalline_index::nli::CONTRADICTION_SETTING_VALUES.contains(&parsed.as_str()) {
        return Err(SettingsError(format!(
            "evolve.contradictions must be {}, got '{value}'",
            crystalline_index::nli::accepted_setting_values()
        )));
    }
    if parsed != "off" && !crystalline_index::nli::LOCAL_NLI_AVAILABLE {
        return Err(SettingsError(
            crystalline_index::nli::NLI_FEATURE_MISSING.to_string(),
        ));
    }
    config
        .evolve
        .get_or_insert_with(EvolveConfig::default)
        .contradictions = Some(parsed);
    Ok(())
}

fn clear_evolve_contradictions(config: &mut GlobalConfig) {
    if let Some(e) = config.evolve.as_mut() {
        e.contradictions = None;
    }
    drop_evolve_if_empty(config);
}

fn evolve_contradictions_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config
        .evolve
        .as_ref()
        .and_then(|e| e.contradictions.as_ref())
        .is_none();
    (config.evolve_contradictions().to_string(), is_default)
}

// --- update.check -----------------------------------------------------------

/// Drop the `update` block once every field in it has been cleared.
fn drop_update_if_empty(config: &mut GlobalConfig) {
    if config.update.as_ref() == Some(&UpdateConfig::default()) {
        config.update = None;
    }
}

fn set_update_check(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value
        .trim()
        .parse()
        .map_err(|_| SettingsError(format!("update.check must be true or false, got '{value}'")))?;
    config.update.get_or_insert_with(Default::default).check = Some(parsed);
    Ok(())
}

fn clear_update_check(config: &mut GlobalConfig) {
    if let Some(u) = config.update.as_mut() {
        u.check = None;
    }
    drop_update_if_empty(config);
}

fn update_check_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.update.as_ref().and_then(|u| u.check).is_none();
    (config.update_check_enabled().to_string(), is_default)
}

// --- update.min_age_hours ---------------------------------------------------

fn set_update_min_age_hours(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let refuse = || {
        SettingsError(format!(
            "update.min_age_hours must be a whole number of hours between 0 and {MAX_UPDATE_MIN_AGE_HOURS}, got '{value}'"
        ))
    };
    let trimmed = value.trim();
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(refuse());
    }
    let parsed: u32 = trimmed.parse().map_err(|_| refuse())?;
    if parsed > MAX_UPDATE_MIN_AGE_HOURS {
        return Err(refuse());
    }
    config
        .update
        .get_or_insert_with(Default::default)
        .min_age_hours = Some(parsed);
    Ok(())
}

fn clear_update_min_age_hours(config: &mut GlobalConfig) {
    if let Some(u) = config.update.as_mut() {
        u.min_age_hours = None;
    }
    drop_update_if_empty(config);
}

fn update_min_age_hours_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config
        .update
        .as_ref()
        .and_then(|u| u.min_age_hours)
        .is_none();
    (config.update_min_age_hours().to_string(), is_default)
}

// --- recall.enabled ----------------------------------------------------------

fn set_recall_enabled(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "recall.enabled must be true or false, got '{value}'"
        ))
    })?;
    config
        .recall
        .get_or_insert_with(RecallConfig::default)
        .enabled = Some(parsed);
    Ok(())
}

fn clear_recall_enabled(config: &mut GlobalConfig) {
    if let Some(r) = config.recall.as_mut() {
        r.enabled = None;
    }
    drop_recall_if_empty(config);
}

fn recall_enabled_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.recall.as_ref().and_then(|r| r.enabled).is_none();
    (config.recall_enabled().to_string(), is_default)
}

// --- recall.limit --------------------------------------------------------

fn set_recall_limit(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: u64 = value.parse().map_err(|_| {
        SettingsError(format!(
            "recall.limit must be between 1 and 5, got '{value}'"
        ))
    })?;
    if !(1..=5).contains(&parsed) {
        return Err(SettingsError(format!(
            "recall.limit must be between 1 and 5, got '{value}'"
        )));
    }
    config
        .recall
        .get_or_insert_with(RecallConfig::default)
        .limit = Some(parsed);
    Ok(())
}

fn clear_recall_limit(config: &mut GlobalConfig) {
    if let Some(r) = config.recall.as_mut() {
        r.limit = None;
    }
    drop_recall_if_empty(config);
}

fn recall_limit_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.recall.as_ref().and_then(|r| r.limit).is_none();
    (config.recall_limit().to_string(), is_default)
}

// --- recall.min_score ------------------------------------------------------

fn set_recall_min_score(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: f64 = value.parse().map_err(|_| {
        SettingsError(format!(
            "recall.min_score must be between 0.0 and 1.0, got '{value}'"
        ))
    })?;
    if !(0.0..=1.0).contains(&parsed) {
        return Err(SettingsError(format!(
            "recall.min_score must be between 0.0 and 1.0, got '{value}'"
        )));
    }
    config
        .recall
        .get_or_insert_with(RecallConfig::default)
        .min_score = Some(parsed);
    Ok(())
}

fn clear_recall_min_score(config: &mut GlobalConfig) {
    if let Some(r) = config.recall.as_mut() {
        r.min_score = None;
    }
    drop_recall_if_empty(config);
}

fn recall_min_score_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.recall.as_ref().and_then(|r| r.min_score).is_none();
    (config.recall_min_score().to_string(), is_default)
}

// --- remote.deadline_ms ----------------------------------------------------

fn set_remote_deadline_ms(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let refused = || {
        SettingsError(format!(
            "remote.deadline_ms must be between 100 and 60000, got '{value}'"
        ))
    };
    let parsed: u64 = value.parse().map_err(|_| refused())?;
    if !(100..=60_000).contains(&parsed) {
        return Err(refused());
    }
    config
        .remote
        .get_or_insert_with(RemoteConfig::default)
        .deadline_ms = Some(parsed);
    Ok(())
}

fn clear_remote_deadline_ms(config: &mut GlobalConfig) {
    if let Some(r) = config.remote.as_mut() {
        r.deadline_ms = None;
    }
    drop_remote_if_empty(config);
}

fn remote_deadline_ms_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.remote.as_ref().and_then(|r| r.deadline_ms).is_none();
    (config.remote_deadline_ms().to_string(), is_default)
}

// --- identity.actor ---------------------------------------------------------

fn set_identity_actor(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SettingsError(
            "identity.actor must not be empty".to_string(),
        ));
    }
    if trimmed.contains(char::is_whitespace) {
        return Err(SettingsError(format!(
            "identity.actor must not contain whitespace, got '{value}'"
        )));
    }
    config
        .identity
        .get_or_insert_with(IdentityConfig::default)
        .actor = Some(trimmed.to_string());
    Ok(())
}

fn clear_identity_actor(config: &mut GlobalConfig) {
    if let Some(i) = config.identity.as_mut() {
        i.actor = None;
    }
    drop_identity_if_empty(config);
}

fn identity_actor_effective(config: &GlobalConfig) -> (String, bool) {
    match config.identity_actor() {
        Some(actor) => (actor.to_string(), false),
        None => (String::new(), true),
    }
}

// --- auth.trusted_header ------------------------------------------------------

fn set_trusted_header(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SettingsError(
            "auth.trusted_header must not be empty".to_string(),
        ));
    }
    if trimmed.contains(char::is_whitespace) {
        return Err(SettingsError(format!(
            "auth.trusted_header must not contain whitespace, got '{value}'"
        )));
    }
    // The served API parses this into an `axum` `HeaderName` when it builds the
    // HTTP surface, and a value that will not parse leaves that surface
    // refusing to come up. Parsing here means a typo is refused at the moment
    // it is typed, rather than accepted now and discovered as a dead endpoint
    // at the next daemon start. The parse over there stays as the second layer.
    if http::HeaderName::try_from(trimmed.to_ascii_lowercase()).is_err() {
        return Err(SettingsError(format!(
            "auth.trusted_header must be a valid HTTP header name - letters, digits or any of \
             !#$%&'*+-.^_`|~, and nothing else - got '{value}'"
        )));
    }
    config
        .auth
        .get_or_insert_with(AuthConfig::default)
        .trusted_header = Some(trimmed.to_string());
    Ok(())
}

fn clear_trusted_header(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut() {
        a.trusted_header = None;
    }
    drop_auth_if_empty(config);
}

fn trusted_header_effective(config: &GlobalConfig) -> (String, bool) {
    match config.auth_trusted_header() {
        Some(header) => (header.to_string(), false),
        None => (String::new(), true),
    }
}

// --- auth.anonymous -----------------------------------------------------------

fn set_anonymous(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "auth.anonymous must be true or false, got '{value}'"
        ))
    })?;
    config
        .auth
        .get_or_insert_with(AuthConfig::default)
        .anonymous = Some(parsed);
    Ok(())
}

fn clear_anonymous(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut() {
        a.anonymous = None;
    }
    drop_auth_if_empty(config);
}

fn anonymous_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.auth.as_ref().and_then(|a| a.anonymous).is_none();
    (config.auth_anonymous().to_string(), is_default)
}

// --- auth.mcp -----------------------------------------------------------

fn set_mcp(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value
        .parse()
        .map_err(|_| SettingsError(format!("auth.mcp must be true or false, got '{value}'")))?;
    config.auth.get_or_insert_with(AuthConfig::default).mcp = Some(parsed);
    Ok(())
}

fn clear_mcp(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut() {
        a.mcp = None;
    }
    drop_auth_if_empty(config);
}

/// The value the configured address gives ([`GlobalConfig::auth_mcp_configured`]):
/// unset is on where `service.http` binds an address other machines can reach.
/// A daemon started with `--http` resolves it from that address instead;
/// `crystalline status` and `doctor` show the running daemon's own answer.
fn mcp_effective(config: &GlobalConfig) -> (String, bool) {
    let state = config.auth_mcp_configured();
    (state.on.to_string(), !state.explicit)
}

// --- auth.oauth -----------------------------------------------------------

fn set_oauth(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value
        .parse()
        .map_err(|_| SettingsError(format!("auth.oauth must be true or false, got '{value}'")))?;
    config.auth.get_or_insert_with(AuthConfig::default).oauth = Some(parsed);
    Ok(())
}

fn clear_oauth(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut() {
        a.oauth = None;
    }
    drop_auth_if_empty(config);
}

#[doc(hidden)]
pub fn oauth_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.auth_oauth_setting().is_none();
    (config.auth_oauth_configured().to_string(), is_default)
}

// --- auth.proxy_headers -------------------------------------------------------

fn set_proxy_headers(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "auth.proxy_headers must be true or false, got '{value}'"
        ))
    })?;
    config
        .auth
        .get_or_insert_with(AuthConfig::default)
        .proxy_headers = Some(parsed);
    Ok(())
}

fn clear_proxy_headers(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut() {
        a.proxy_headers = None;
    }
    drop_auth_if_empty(config);
}

fn proxy_headers_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.auth.as_ref().and_then(|a| a.proxy_headers).is_none();
    (config.auth_proxy_headers().to_string(), is_default)
}

// --- auth.max_users -----------------------------------------------------------

fn set_max_users(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: u32 = value.trim().parse().map_err(|_| {
        SettingsError(format!(
            "auth.max_users must be a positive integer, got '{value}'"
        ))
    })?;
    if parsed == 0 {
        return Err(SettingsError(
            "auth.max_users must be at least 1: zero would refuse every trusted-header identity"
                .to_string(),
        ));
    }
    config
        .auth
        .get_or_insert_with(AuthConfig::default)
        .max_users = Some(parsed);
    Ok(())
}

fn clear_max_users(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut() {
        a.max_users = None;
    }
    drop_auth_if_empty(config);
}

fn max_users_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config.auth.as_ref().and_then(|a| a.max_users).is_none();
    (config.auth_max_users().to_string(), is_default)
}

// --- auth.invites.* -----------------------------------------------------------

/// Drop an emptied `auth.invites` block, then an `auth` block emptied by
/// that, for the reason [`drop_login_if_empty`] states.
fn drop_invites_if_empty(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut()
        && a.invites.as_ref() == Some(&InvitesConfig::default())
    {
        a.invites = None;
    }
    drop_auth_if_empty(config);
}

fn set_invites_managers(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: bool = value.parse().map_err(|_| {
        SettingsError(format!(
            "auth.invites.managers must be true or false, got '{value}'"
        ))
    })?;
    config
        .auth
        .get_or_insert_with(AuthConfig::default)
        .invites
        .get_or_insert_with(InvitesConfig::default)
        .managers = Some(parsed);
    Ok(())
}

fn clear_invites_managers(config: &mut GlobalConfig) {
    if let Some(i) = config.auth.as_mut().and_then(|a| a.invites.as_mut()) {
        i.managers = None;
    }
    drop_invites_if_empty(config);
}

fn invites_managers_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config
        .auth
        .as_ref()
        .and_then(|a| a.invites.as_ref())
        .and_then(|i| i.managers)
        .is_none();
    (config.auth_invites_managers().to_string(), is_default)
}

// --- auth.login.* -------------------------------------------------------------

fn login_mut(config: &mut GlobalConfig) -> &mut LoginConfig {
    config
        .auth
        .get_or_insert_with(AuthConfig::default)
        .login
        .get_or_insert_with(LoginConfig::default)
}

/// Drop an emptied `auth.login` block, then an `auth` block emptied by that,
/// for the reason [`drop_oidc_if_empty`] states: unsetting the last key in a
/// block must leave the file as it was before the first one was set.
fn drop_login_if_empty(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut()
        && a.login.as_ref() == Some(&LoginConfig::default())
    {
        a.login = None;
    }
    drop_auth_if_empty(config);
}

fn set_login_free_attempts(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: u32 = value.trim().parse().map_err(|_| {
        SettingsError(format!(
            "auth.login.free_attempts must be a whole number of attempts, got '{value}'"
        ))
    })?;
    // Zero is a legitimate setting here, unlike auth.max_users: it means the
    // very first failure for a name is already delayed.
    login_mut(config).free_attempts = Some(parsed);
    Ok(())
}

fn clear_login_free_attempts(config: &mut GlobalConfig) {
    if let Some(l) = config.auth.as_mut().and_then(|a| a.login.as_mut()) {
        l.free_attempts = None;
    }
    drop_login_if_empty(config);
}

fn login_free_attempts_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config
        .auth
        .as_ref()
        .and_then(|a| a.login.as_ref())
        .and_then(|l| l.free_attempts)
        .is_none();
    (config.auth_login_free_attempts().to_string(), is_default)
}

fn set_login_max_delay(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: u64 = value.trim().parse().map_err(|_| {
        SettingsError(format!(
            "auth.login.max_delay must be a whole number of seconds, got '{value}'"
        ))
    })?;
    // Zero is how this key spells off, so it is the one value that must not
    // be refused.
    login_mut(config).max_delay = Some(parsed);
    Ok(())
}

fn clear_login_max_delay(config: &mut GlobalConfig) {
    if let Some(l) = config.auth.as_mut().and_then(|a| a.login.as_mut()) {
        l.max_delay = None;
    }
    drop_login_if_empty(config);
}

fn login_max_delay_effective(config: &GlobalConfig) -> (String, bool) {
    let is_default = config
        .auth
        .as_ref()
        .and_then(|a| a.login.as_ref())
        .and_then(|l| l.max_delay)
        .is_none();
    (
        config.auth_login_max_delay().as_secs().to_string(),
        is_default,
    )
}

// --- auth.oidc.* --------------------------------------------------------------

/// The placeholder in the tenant-independent Entra discovery url, lowercased
/// so a `{tenantId}` copied off a portal page matches too.
///
/// Shared with the relying party rather than spelled twice: `set_oidc_issuer`
/// is one way the issuer reaches the config and `CRYSTALLINE_AUTH_OIDC_ISSUER`
/// is another, and a guard that only one of them applies is a guard that does
/// not hold.
pub const ENTRA_TEMPLATE_MARKER: &str = "{tenantid}";

/// What to say when the template turns up, wherever it turns up.
pub const ENTRA_TEMPLATE_HELP: &str = "this is the tenant-independent Entra discovery template, not your issuer - use the \
     tenant-specific URL https://login.microsoftonline.com/<your-tenant-id>/v2.0";

/// What to say when one of the tenant-independent Entra endpoints turns up.
/// They are worse than the template: they discover cleanly and then refuse
/// every token as an issuer mismatch, which nobody can read back to this.
pub const ENTRA_TENANT_INDEPENDENT_HELP: &str = "common, organizations and consumers are the tenant-independent Entra endpoints, not \
     your issuer - they discover fine and then refuse every token as an issuer mismatch; use \
     the tenant-specific URL https://login.microsoftonline.com/<your-tenant-id>/v2.0";

/// Why `issuer` cannot be an issuer, when it is one of the Entra values an
/// operator pastes off a portal page: the `{tenantid}` template, or the
/// `common`, `organizations` and `consumers` endpoints. `None` means it may
/// still be wrong, but not in a way this guard knows about.
///
/// One function for both places the issuer can arrive through - the settings
/// registry and the environment overlay - so the two guards cannot drift.
pub fn entra_issuer_problem(issuer: &str) -> Option<&'static str> {
    let lower = issuer.to_ascii_lowercase();
    if lower.contains(ENTRA_TEMPLATE_MARKER) {
        return Some(ENTRA_TEMPLATE_HELP);
    }
    let (_, after_host) = lower.split_once("login.microsoftonline.com/")?;
    let first_segment = after_host.split('/').next().unwrap_or("");
    matches!(first_segment, "common" | "organizations" | "consumers")
        .then_some(ENTRA_TENANT_INDEPENDENT_HELP)
}

/// The `auth.oidc` block, created on demand so the first `auth.oidc.*` write
/// materializes it and every later one reuses it.
fn oidc_mut(config: &mut GlobalConfig) -> &mut OidcConfig {
    config
        .auth
        .get_or_insert_with(AuthConfig::default)
        .oidc
        .get_or_insert_with(OidcConfig::default)
}

/// Drop an emptied `auth.oidc` block, then an `auth` block emptied by that.
/// Unsetting the last oidc key must leave the config exactly as it was before
/// the first one was set, not a file carrying two empty maps.
fn drop_oidc_if_empty(config: &mut GlobalConfig) {
    if let Some(a) = config.auth.as_mut()
        && a.oidc.as_ref() == Some(&OidcConfig::default())
    {
        a.oidc = None;
    }
    drop_auth_if_empty(config);
}

/// Trim and reject an empty `auth.oidc.*` string, the shape every key in the
/// block shares. `unset` is how a key is removed; an empty string would
/// otherwise write a present-but-blank value the relying party would have to
/// second-guess.
fn oidc_value(key: &str, value: &str) -> Result<String, SettingsError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SettingsError(format!(
            "{key} must not be empty - unset it instead to turn it off"
        )));
    }
    Ok(trimmed.to_string())
}

/// One `auth.oidc.*` string field's effective value: the configured value, or
/// empty and flagged as a default when the block or the field is absent.
fn oidc_effective(
    config: &GlobalConfig,
    field: fn(&OidcConfig) -> Option<&String>,
) -> (String, bool) {
    match config.auth_oidc().and_then(field) {
        Some(v) => (v.clone(), false),
        None => (String::new(), true),
    }
}

/// Clear one `auth.oidc.*` field, then drop the block (and the `auth` block
/// above it) if that emptied it. The write-side twin of [`oidc_effective`].
fn clear_oidc(config: &mut GlobalConfig, field: fn(&mut OidcConfig) -> &mut Option<String>) {
    if let Some(o) = config.auth.as_mut().and_then(|a| a.oidc.as_mut()) {
        *field(o) = None;
    }
    drop_oidc_if_empty(config);
}

fn set_oidc_issuer(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let issuer = oidc_value("auth.oidc.issuer", value)?;
    // The tenant-independent Entra discovery template is the one wrong value
    // people paste from a portal page, and it fails much later as an issuer
    // mismatch on a token nobody can read. Refuse it here, where the fix is a
    // sentence away.
    if let Some(help) = entra_issuer_problem(&issuer) {
        return Err(SettingsError(help.to_string()));
    }
    oidc_mut(config).issuer = Some(issuer);
    Ok(())
}

fn clear_oidc_issuer(config: &mut GlobalConfig) {
    clear_oidc(config, |o| &mut o.issuer);
}

fn oidc_issuer_effective(config: &GlobalConfig) -> (String, bool) {
    oidc_effective(config, |o| o.issuer.as_ref())
}

fn set_oidc_client_id(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let id = oidc_value("auth.oidc.client_id", value)?;
    oidc_mut(config).client_id = Some(id);
    Ok(())
}

fn clear_oidc_client_id(config: &mut GlobalConfig) {
    clear_oidc(config, |o| &mut o.client_id);
}

fn oidc_client_id_effective(config: &GlobalConfig) -> (String, bool) {
    oidc_effective(config, |o| o.client_id.as_ref())
}

// --- automation.* --------------------------------------------------------------

fn automation_mut(config: &mut GlobalConfig) -> &mut AutomationConfig {
    config
        .automation
        .get_or_insert_with(AutomationConfig::default)
}

fn webhook_mut(config: &mut GlobalConfig) -> &mut WebhookConfig {
    automation_mut(config)
        .webhook
        .get_or_insert_with(WebhookConfig::default)
}

/// Drop an emptied `automation.webhook` block, then an `automation` block
/// emptied by that, so unsetting the last key leaves the file as it was.
fn drop_automation_if_empty(config: &mut GlobalConfig) {
    if let Some(a) = config.automation.as_mut()
        && a.webhook.as_ref() == Some(&WebhookConfig::default())
    {
        a.webhook = None;
    }
    if config.automation.as_ref() == Some(&AutomationConfig::default()) {
        config.automation = None;
    }
}

fn clear_webhook(config: &mut GlobalConfig, field: fn(&mut WebhookConfig) -> &mut Option<String>) {
    if let Some(w) = config.automation.as_mut().and_then(|a| a.webhook.as_mut()) {
        *field(w) = None;
    }
    drop_automation_if_empty(config);
}

fn webhook_effective(
    config: &GlobalConfig,
    field: fn(&WebhookConfig) -> Option<&String>,
) -> (String, bool) {
    match config
        .automation
        .as_ref()
        .and_then(|a| a.webhook.as_ref())
        .and_then(field)
    {
        Some(v) => (v.clone(), false),
        None => (String::new(), true),
    }
}

fn set_webhook_url(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"));
    match rest {
        Some(host_and_path)
            if !host_and_path.is_empty() && !host_and_path.contains(char::is_whitespace) =>
        {
            webhook_mut(config).url = Some(trimmed.to_string());
            Ok(())
        }
        _ => Err(SettingsError(format!(
            "automation.webhook.url must be a http:// or https:// url, got '{value}'"
        ))),
    }
}

fn clear_webhook_url(config: &mut GlobalConfig) {
    clear_webhook(config, |w| &mut w.url);
}

fn webhook_url_effective(config: &GlobalConfig) -> (String, bool) {
    webhook_effective(config, |w| w.url.as_ref())
}

fn set_webhook_secret(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SettingsError(
            "automation.webhook.secret must not be empty - unset it instead to turn it off"
                .to_string(),
        ));
    }
    webhook_mut(config).secret = Some(trimmed.to_string());
    Ok(())
}

fn clear_webhook_secret(config: &mut GlobalConfig) {
    clear_webhook(config, |w| &mut w.secret);
}

/// Raw like every secret sibling: the registry entry is `secret: true`, and
/// [`SettingSpec::display`] turns this into [`SECRET_DISPLAY`].
fn webhook_secret_effective(config: &GlobalConfig) -> (String, bool) {
    webhook_effective(config, |w| w.secret.as_ref())
}

fn set_evolve_threshold(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let parsed: u64 = value.trim().parse().map_err(|_| {
        SettingsError(format!(
            "automation.evolve_threshold must be a whole number of findings, got '{value}'"
        ))
    })?;
    if parsed == 0 {
        return Err(SettingsError(
            "automation.evolve_threshold must be at least 1".to_string(),
        ));
    }
    automation_mut(config).evolve_threshold = Some(parsed);
    Ok(())
}

fn clear_evolve_threshold(config: &mut GlobalConfig) {
    if let Some(a) = config.automation.as_mut() {
        a.evolve_threshold = None;
    }
    drop_automation_if_empty(config);
}

fn evolve_threshold_effective(config: &GlobalConfig) -> (String, bool) {
    let stored = config.automation.as_ref().and_then(|a| a.evolve_threshold);
    (
        config.automation_evolve_threshold().to_string(),
        stored.is_none(),
    )
}

fn set_oidc_client_secret(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let secret = oidc_value("auth.oidc.client_secret", value)?;
    oidc_mut(config).client_secret = Some(secret);
    Ok(())
}

fn clear_oidc_client_secret(config: &mut GlobalConfig) {
    clear_oidc(config, |o| &mut o.client_secret);
}

/// Raw like every sibling: the registry entry is `secret: true`, and
/// [`SettingSpec::display`] is what turns this into [`SECRET_DISPLAY`]
/// before it reaches `config show`, the `configure` tool result or `doctor`.
fn oidc_client_secret_effective(config: &GlobalConfig) -> (String, bool) {
    oidc_effective(config, |o| o.client_secret.as_ref())
}

fn set_oidc_name(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let name = oidc_value("auth.oidc.name", value)?;
    oidc_mut(config).name = Some(name);
    Ok(())
}

fn clear_oidc_name(config: &mut GlobalConfig) {
    clear_oidc(config, |o| &mut o.name);
}

fn oidc_name_effective(config: &GlobalConfig) -> (String, bool) {
    oidc_effective(config, |o| o.name.as_ref())
}

fn set_oidc_scopes(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    // Scopes are space separated on the wire, so the stored form is the wire
    // form with its internal spacing normalized: a value pasted with newlines
    // or double spaces still produces one valid scope parameter.
    let scopes = oidc_value("auth.oidc.scopes", value)?;
    let normalized = scopes.split_whitespace().collect::<Vec<_>>().join(" ");
    oidc_mut(config).scopes = Some(normalized);
    Ok(())
}

fn clear_oidc_scopes(config: &mut GlobalConfig) {
    clear_oidc(config, |o| &mut o.scopes);
}

fn oidc_scopes_effective(config: &GlobalConfig) -> (String, bool) {
    oidc_effective(config, |o| o.scopes.as_ref())
}

fn set_oidc_default_role(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let raw = oidc_value("auth.oidc.default_role", value)?;
    // Parsed through the one role type the accounts database uses, so this key
    // can never name a role that does not exist, and stored in that type's own
    // spelling so casing is canonical on the way in.
    let role: Role = raw.parse().map_err(|_| {
        SettingsError(format!(
            "auth.oidc.default_role must be none, viewer, editor or admin, got '{value}'"
        ))
    })?;
    oidc_mut(config).default_role = Some(role.as_str().to_string());
    Ok(())
}

fn clear_oidc_default_role(config: &mut GlobalConfig) {
    clear_oidc(config, |o| &mut o.default_role);
}

fn oidc_default_role_effective(config: &GlobalConfig) -> (String, bool) {
    match config.auth_oidc().and_then(|o| o.default_role.as_ref()) {
        Some(role) => (role.clone(), false),
        // The same constant the relying party provisions at, so what this key
        // says it does when unset and what a sign-in then does cannot drift.
        None => (
            crate::auth_store::DEFAULT_OIDC_ROLE.as_str().to_string(),
            true,
        ),
    }
}

/// The path the callback is served at, absolute on this instance's HTTP
/// surface. A configured `auth.oidc.redirect_uri` has to end here, because
/// that is where the browser the provider redirects actually lands.
///
/// Spelled once, and pinned against the router's own constant by
/// `rest::oidc`'s `the_validated_callback_path_is_the_one_this_router_serves`.
pub const OIDC_CALLBACK_PATH: &str = "/api/v1/auth/oidc/callback";

/// Why `value` cannot be the address a provider sends a browser back to, or
/// `None` when it can.
///
/// One function for both places the key arrives through - the settings
/// registry and the environment overlay - so the two guards cannot drift,
/// exactly as [`entra_issuer_problem`] does for the issuer.
///
/// Three rules, and each one is a mistake an operator makes rather than a
/// theoretical shape: the value has to be an absolute url (a path alone is
/// what somebody writes who expects the host to be filled in), it has to be
/// https unless it is a development server on loopback (an identity crossing
/// plaintext is the one thing this whole flow exists to avoid), and it has to
/// end at the callback this instance actually serves (anything else registers
/// an address the browser never reaches).
pub fn oidc_redirect_uri_problem(value: &str) -> Option<String> {
    let key = "auth.oidc.redirect_uri";
    // First: a url parser reads a backslash as '/', so the prefix and the
    // dot-segment checks below would read another path than the one written.
    if value.contains('\\') {
        return Some(format!(
            "{key} cannot be '{value}': {}",
            PathProblem::Backslash.sentence()
        ));
    }
    let Ok(url) = url::Url::parse(value.trim()) else {
        return Some(format!(
            "{key} must be an absolute url, for example \
             https://knowledge.example.com{OIDC_CALLBACK_PATH}, got '{value}'"
        ));
    };
    let loopback = match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => {
            return Some(format!(
                "{key} must be an https url - an identity is what comes back to it; \
                 http is allowed only on loopback, for a development server"
            ));
        }
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Some(format!(
            "{key} must end in {OIDC_CALLBACK_PATH}, with no query and no fragment - \
             that is the one address this instance serves the callback at, and the \
             provider has to have it registered in exactly that spelling"
        ));
    }
    // The dot segments are read from the text as written: the parser has
    // already resolved them away in `url.path()`.
    let written = value.trim().split(['?', '#']).next().unwrap_or("");
    let written_path = written.split_once("://").map_or(written, |(_, rest)| rest);
    if let Some(dots) = written_path
        .split('/')
        .skip(1)
        .find(|segment| *segment == "." || *segment == "..")
    {
        return Some(format!(
            "{key} cannot be '{value}': {}",
            PathProblem::DotSegment(dots.to_string()).sentence()
        ));
    }
    let Some(prefix) = url.path().strip_suffix(OIDC_CALLBACK_PATH) else {
        return Some(format!(
            "{key} must end in {OIDC_CALLBACK_PATH}, with no query and no fragment - \
             that is the one address this instance serves the callback at (under the \
             path of service.public_url when it has one), and the provider has to have \
             it registered in exactly that spelling"
        ));
    };
    if let Err(problem) = BasePath::parse(prefix) {
        return Some(format!("{key} cannot be '{value}': {}", problem.sentence()));
    }
    None
}

fn set_oidc_redirect_uri(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    let uri = oidc_value("auth.oidc.redirect_uri", value)?;
    if let Some(problem) = oidc_redirect_uri_problem(&uri) {
        return Err(SettingsError(problem));
    }
    oidc_mut(config).redirect_uri = Some(uri);
    Ok(())
}

fn clear_oidc_redirect_uri(config: &mut GlobalConfig) {
    clear_oidc(config, |o| &mut o.redirect_uri);
}

/// The key, spelled once for the pair check.
pub const OIDC_REDIRECT_URI_KEY: &str = "auth.oidc.redirect_uri";

/// Why `redirect_uri` does not sit under the path of `public` (no path when
/// `public` is `None`), or `None` when it does.
pub fn oidc_redirect_prefix_problem(
    redirect_uri: &str,
    public: Option<&PublicBase>,
) -> Option<String> {
    let url = url::Url::parse(redirect_uri.trim()).ok()?;
    let prefix = url.path().strip_suffix(OIDC_CALLBACK_PATH)?;
    let wanted = public.map(|base| base.path().as_str()).unwrap_or("");
    if prefix == wanted {
        return None;
    }
    Some(match public {
        Some(base) => format!(
            "{OIDC_REDIRECT_URI_KEY} ({redirect_uri}) and {PUBLIC_URL_KEY} ({base}) name \
             different paths; the callback has to be {base}{OIDC_CALLBACK_PATH}"
        ),
        None => format!(
            "{OIDC_REDIRECT_URI_KEY} ({redirect_uri}) carries the path '{prefix}', but \
             {PUBLIC_URL_KEY} is not set, so the callback must be at {OIDC_CALLBACK_PATH} \
             with no path in front; set {PUBLIC_URL_KEY} to the address with '{prefix}'"
        ),
    })
}

/// The pair rule over a whole config: a configured redirect uri sits under
/// the path of `service.public_url`.
pub fn oidc_pair_problem(config: &GlobalConfig) -> Option<String> {
    let redirect_uri = config
        .auth_oidc()?
        .redirect_uri
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())?;
    oidc_redirect_prefix_problem(redirect_uri, public_base(config).as_ref())
}

/// [`apply`] for a person standing at `configure` or `config set`: the write,
/// then the pair rule over the effective config it leaves (file plus
/// environment). A refused write changes nothing. The environment overlay
/// keeps plain [`apply`], so two variables never refuse each other by the
/// order they arrive in; `OidcSettings::resolve` checks the pair at startup.
///
/// The refusal cites the effective value of each key, which may come from the
/// environment rather than the file: when `CRYSTALLINE_SERVICE_PUBLIC_URL` is
/// set, a `config set auth.oidc.redirect_uri` is checked against that value
/// and its sentence names it, because it is what the running server uses.
pub fn apply_checked(
    file: &mut GlobalConfig,
    overlay: &EnvOverlay,
    key: &str,
    value: &str,
) -> Result<(), SettingsError> {
    let mut next = file.clone();
    apply(&mut next, key, value)?;
    check_pair(&next, overlay, key)?;
    *file = next;
    Ok(())
}

/// Refuse a `database.*` key while the configuration is kept in the
/// database: that block decides where the configuration lives, so it comes
/// from config.yaml and the environment only and never from the document.
pub fn refuse_database_key_in_document(key: &str) -> Result<(), SettingsError> {
    if key == "database" || key.starts_with("database.") {
        return Err(SettingsError(format!(
            "{key} cannot be changed while the configuration is kept in the database; the database settings come from config.yaml and the environment only, so edit config.yaml or the variable and restart"
        )));
    }
    Ok(())
}

/// Refuse `service.http` while the configuration is kept in the database:
/// on Postgres the endpoint is bound before the instance takes the database
/// over and reads the document, so a value saved there could never apply.
pub fn refuse_bind_key_in_document(key: &str) -> Result<(), SettingsError> {
    if key == "service.http" {
        return Err(SettingsError(format!(
            "{key} cannot be changed while the configuration is kept in the database: the endpoint is bound before the database is read, so a value saved there never applies; set CRYSTALLINE_SERVICE_HTTP or service.http in config.yaml and restart"
        )));
    }
    Ok(())
}

/// Refuse a `service.public_url` set while the configuration is kept in the
/// database when it would move the base path away from the one the instance
/// works out before the takeover, from `base` (config.yaml) and the
/// environment: the early probes are served under that one and the full
/// router under the one read after the takeover, so a different path saved
/// in the document would split the two. A url with the same path, or none
/// where there is none, stays settable. `value` is the value a set writes,
/// `None` for an unset, which is always allowed: the document then holds no
/// url and the base's is the one read on both sides. A value the setter
/// refuses is left to the setter's own error.
pub fn refuse_public_url_in_document(
    base: &GlobalConfig,
    overlay: &EnvOverlay,
    key: &str,
    value: Option<&str>,
) -> Result<(), SettingsError> {
    let (PUBLIC_URL_KEY, Some(value)) = (key, value) else {
        return Ok(());
    };
    let mut next = base.clone();
    if apply(&mut next, key, value).is_err() {
        return Ok(());
    }
    let before = base_path(&overlay.apply(base));
    let after = base_path(&overlay.apply(&next));
    if before != after {
        let shown = |path: &BasePath| {
            if path.is_root() {
                "/".to_string()
            } else {
                path.as_str().to_string()
            }
        };
        return Err(SettingsError(format!(
            "{key} cannot be set to '{value}' while the configuration is kept in the database: it would move the base path from {} to {}, and the base path is read before the database is read, so it would apply to only part of the server; set CRYSTALLINE_SERVICE_PUBLIC_URL or service.public_url in config.yaml and restart",
            shown(&before),
            shown(&after)
        )));
    }
    Ok(())
}

/// [`unset`] with the same pair rule as [`apply_checked`]: taking
/// `service.public_url` away from under a configured redirect uri that
/// carries a prefix is refused, and changes nothing.
pub fn unset_checked(
    file: &mut GlobalConfig,
    overlay: &EnvOverlay,
    key: &str,
) -> Result<(), SettingsError> {
    let mut next = file.clone();
    unset(&mut next, key)?;
    check_pair(&next, overlay, key)?;
    *file = next;
    Ok(())
}

/// The pair rule of [`apply_checked`] on its own, over `next` as the
/// persisted layers give it (the engine passes a document merged with its
/// base): a write of `service.public_url` or `auth.oidc.redirect_uri` that
/// leaves the effective pair inconsistent is refused.
pub fn check_pair(
    next: &GlobalConfig,
    overlay: &EnvOverlay,
    key: &str,
) -> Result<(), SettingsError> {
    if (key == PUBLIC_URL_KEY || key == OIDC_REDIRECT_URI_KEY)
        && let Some(problem) = oidc_pair_problem(&overlay.apply(next))
    {
        return Err(SettingsError(problem));
    }
    Ok(())
}

fn oidc_redirect_uri_effective(config: &GlobalConfig) -> (String, bool) {
    oidc_effective(config, |o| o.redirect_uri.as_ref())
}

// --- domains_root ----------------------------------------------------------

fn set_domains_root(config: &mut GlobalConfig, value: &str) -> Result<(), SettingsError> {
    if value.trim().is_empty() {
        return Err(SettingsError("domains_root must not be empty".to_string()));
    }
    config.domains_root = Some(PathBuf::from(value.trim()));
    Ok(())
}

fn clear_domains_root(config: &mut GlobalConfig) {
    config.domains_root = None;
}

fn domains_root_effective(config: &GlobalConfig) -> (String, bool) {
    // The shown value is always the resolved root (the configured path or the
    // built-in default), so an operator sees where domains actually land; the
    // default flag reflects whether it was explicitly set.
    (
        config.domains_root().display().to_string(),
        config.domains_root.is_none(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known_keys() -> Vec<&'static str> {
        registry().iter().map(|s| s.key).collect()
    }

    /// In document mode a `service.public_url` set must leave the base path
    /// the instance works out before the takeover (config.yaml and the
    /// environment) as it is, both ways round; the same path stays settable
    /// and an unset is always allowed.
    #[test]
    fn a_public_url_in_document_keeps_the_pre_takeover_base_path() {
        let with_path = |url: &str| {
            let mut cfg = GlobalConfig::default();
            apply(&mut cfg, PUBLIC_URL_KEY, url).unwrap();
            cfg
        };
        let none = EnvOverlay::default();
        let refuse = |base: &GlobalConfig, overlay: &EnvOverlay, value: Option<&str>| {
            refuse_public_url_in_document(base, overlay, PUBLIC_URL_KEY, value)
        };

        // A document without a path over a base with one.
        let base = with_path("https://kb.example/crystalline");
        let err = refuse(&base, &none, Some("https://kb.example")).unwrap_err();
        assert!(
            err.0.contains("from /crystalline to /")
                && err.0.contains("CRYSTALLINE_SERVICE_PUBLIC_URL"),
            "{err}"
        );
        refuse(&base, &none, Some("https://other.example/crystalline/")).unwrap();
        refuse(&base, &none, None).unwrap();

        // A document with a path over a base without one.
        let base = with_path("https://kb.example");
        let err = refuse(&base, &none, Some("https://kb.example/crystalline")).unwrap_err();
        assert!(err.0.contains("from / to /crystalline"), "{err}");
        refuse(&base, &none, Some("https://other.example/")).unwrap();
        let err = refuse(
            &GlobalConfig::default(),
            &none,
            Some("https://kb.example/kb"),
        )
        .unwrap_err();
        assert!(err.0.contains("from / to /kb"), "{err}");
        refuse(&GlobalConfig::default(), &none, Some("https://kb.example")).unwrap();

        // The environment wins over both, so nothing a set saves moves it.
        let env = EnvOverlay::from_vars([(
            "CRYSTALLINE_SERVICE_PUBLIC_URL".to_string(),
            "https://kb.example/team".to_string(),
        )])
        .unwrap();
        refuse(&base, &env, Some("https://kb.example/crystalline")).unwrap();

        // Other keys and values the setter refuses are not this check's.
        refuse_public_url_in_document(&base, &none, "service.allowed_hosts", Some("x")).unwrap();
        refuse(&base, &none, Some("not a url")).unwrap();
    }

    #[test]
    fn registry_lists_exactly_the_fifty_six_keys_in_order() {
        assert_eq!(
            known_keys(),
            vec![
                "domains_root",
                "github.enabled",
                "github.stacks",
                "github.share_identity",
                "github.agent_identity",
                "github.poll_secs",
                "github.api_url",
                "github.oauth_client_id",
                "service.read_only",
                "service.http",
                "service.ui",
                "service.api",
                "service.allowed_hosts",
                "service.public_url",
                "service.response_format",
                "skills.serve",
                "database.backend",
                "database.url",
                "database.schema",
                "database.iam_auth",
                "database.iam_region",
                "database.iam_host",
                "embeddings.acceleration",
                "search.salience_weight",
                "search.retired_weight",
                "index.files",
                "capture.similar",
                "evolve.contradictions",
                "recall.enabled",
                "recall.limit",
                "recall.min_score",
                "remote.deadline_ms",
                "identity.actor",
                "auth.trusted_header",
                "auth.anonymous",
                "auth.mcp",
                "auth.oauth",
                "auth.max_users",
                "auth.proxy_headers",
                "auth.oidc.issuer",
                "auth.oidc.client_id",
                "auth.oidc.client_secret",
                "auth.oidc.name",
                "auth.oidc.scopes",
                "auth.oidc.default_role",
                "auth.oidc.redirect_uri",
                "auth.login.free_attempts",
                "auth.login.max_delay",
                "auth.invites.managers",
                "automation.webhook.url",
                "automation.webhook.secret",
                "automation.evolve_threshold",
                "update.check",
                "update.min_age_hours",
                "reflection.cite_shared",
                "reflection.backup_sources",
            ]
        );
    }

    /// The operator keys are the instance's network, database and sign-in:
    /// every `auth.*`, `database.*` and `service.*` key plus the two GitHub
    /// keys that decide which GitHub this instance talks to and as which app,
    /// and the two `reflection.*` keys that decide what a Reflection page may
    /// carry from other domains (and so what an unattended run may read).
    /// No surface outside the CLI lists, reads back or sets one of these.
    #[test]
    fn the_operator_keys_are_the_network_the_database_and_sign_in() {
        let operator: Vec<&str> = registry()
            .iter()
            .filter(|s| s.operator_only)
            .map(|s| s.key)
            .collect();
        assert_eq!(
            operator,
            vec![
                "github.api_url",
                "github.oauth_client_id",
                "service.read_only",
                "service.http",
                "service.ui",
                "service.api",
                "service.allowed_hosts",
                "service.public_url",
                "database.backend",
                "database.url",
                "database.schema",
                "database.iam_auth",
                "database.iam_region",
                "database.iam_host",
                "auth.trusted_header",
                "auth.anonymous",
                "auth.mcp",
                "auth.oauth",
                "auth.max_users",
                "auth.proxy_headers",
                "auth.oidc.issuer",
                "auth.oidc.client_id",
                "auth.oidc.client_secret",
                "auth.oidc.name",
                "auth.oidc.scopes",
                "auth.oidc.default_role",
                "auth.oidc.redirect_uri",
                "auth.login.free_attempts",
                "auth.login.max_delay",
                "auth.invites.managers",
                "automation.webhook.url",
                "automation.webhook.secret",
                "automation.evolve_threshold",
                "update.check",
                "update.min_age_hours",
                "reflection.cite_shared",
                "reflection.backup_sources",
            ]
        );
        // The rule, not only the list: a key added under one of the three
        // blocks is an operator key without anybody remembering to say so.
        for spec in registry() {
            let by_rule = spec.key.starts_with("auth.")
                || spec.key.starts_with("database.")
                || (spec.key.starts_with("service.") && spec.key != "service.response_format")
                || spec.key == "github.api_url"
                || spec.key == "github.oauth_client_id"
                || spec.key.starts_with("automation.")
                || spec.key.starts_with("update.")
                || spec.key == "reflection.cite_shared"
                || spec.key == "reflection.backup_sources";
            assert_eq!(spec.operator_only, by_rule, "{}", spec.key);
            assert_eq!(is_operator_key(spec.key), by_rule, "{}", spec.key);
            assert!(is_known_key(spec.key), "{}", spec.key);
        }
        assert!(!is_operator_key("no.such.key"));
        assert!(!is_known_key("no.such.key"));
    }

    /// What an agent sees: the snapshot without the operator keys, and an
    /// unknown-key error that names only the keys an agent may change.
    #[test]
    fn the_agent_snapshot_and_the_agent_unknown_key_error_name_no_operator_key() {
        let views = agent_snapshot(&GlobalConfig::default(), &EnvOverlay::default());
        assert_eq!(views.len(), 19);
        assert!(views.iter().all(|v| !is_operator_key(&v.key)));
        assert!(views.iter().any(|v| v.key == "github.enabled"));
        assert!(views.iter().any(|v| v.key == "service.response_format"));

        let err = unknown_agent_key("zzz.bogus").to_string();
        assert!(
            err.starts_with("Unknown setting zzz.bogus. Known settings: "),
            "{err}"
        );
        assert!(err.contains("github.enabled"), "{err}");
        for spec in registry().iter().filter(|s| s.operator_only) {
            assert!(!err.contains(spec.key), "{} leaked into {err}", spec.key);
        }
    }

    #[test]
    fn env_var_derives_mechanically_from_every_key() {
        let derived: Vec<(&str, String)> =
            registry().iter().map(|s| (s.key, s.env_var())).collect();
        assert_eq!(
            derived,
            vec![
                ("domains_root", "CRYSTALLINE_DOMAINS_ROOT".to_string()),
                ("github.enabled", "CRYSTALLINE_GITHUB_ENABLED".to_string()),
                ("github.stacks", "CRYSTALLINE_GITHUB_STACKS".to_string()),
                (
                    "github.share_identity",
                    "CRYSTALLINE_GITHUB_SHARE_IDENTITY".to_string()
                ),
                (
                    "github.agent_identity",
                    "CRYSTALLINE_GITHUB_AGENT_IDENTITY".to_string()
                ),
                (
                    "github.poll_secs",
                    "CRYSTALLINE_GITHUB_POLL_SECS".to_string()
                ),
                ("github.api_url", "CRYSTALLINE_GITHUB_API_URL".to_string()),
                (
                    "github.oauth_client_id",
                    "CRYSTALLINE_GITHUB_OAUTH_CLIENT_ID".to_string()
                ),
                (
                    "service.read_only",
                    "CRYSTALLINE_SERVICE_READ_ONLY".to_string()
                ),
                ("service.http", "CRYSTALLINE_SERVICE_HTTP".to_string()),
                ("service.ui", "CRYSTALLINE_SERVICE_UI".to_string()),
                ("service.api", "CRYSTALLINE_SERVICE_API".to_string()),
                (
                    "service.allowed_hosts",
                    "CRYSTALLINE_SERVICE_ALLOWED_HOSTS".to_string()
                ),
                (
                    "service.public_url",
                    "CRYSTALLINE_SERVICE_PUBLIC_URL".to_string()
                ),
                (
                    "service.response_format",
                    "CRYSTALLINE_SERVICE_RESPONSE_FORMAT".to_string()
                ),
                ("skills.serve", "CRYSTALLINE_SKILLS_SERVE".to_string()),
                (
                    "database.backend",
                    "CRYSTALLINE_DATABASE_BACKEND".to_string()
                ),
                ("database.url", "CRYSTALLINE_DATABASE_URL".to_string()),
                ("database.schema", "CRYSTALLINE_DATABASE_SCHEMA".to_string()),
                (
                    "database.iam_auth",
                    "CRYSTALLINE_DATABASE_IAM_AUTH".to_string()
                ),
                (
                    "database.iam_region",
                    "CRYSTALLINE_DATABASE_IAM_REGION".to_string()
                ),
                (
                    "database.iam_host",
                    "CRYSTALLINE_DATABASE_IAM_HOST".to_string()
                ),
                (
                    "embeddings.acceleration",
                    "CRYSTALLINE_EMBEDDINGS_ACCELERATION".to_string()
                ),
                (
                    "search.salience_weight",
                    "CRYSTALLINE_SEARCH_SALIENCE_WEIGHT".to_string()
                ),
                (
                    "search.retired_weight",
                    "CRYSTALLINE_SEARCH_RETIRED_WEIGHT".to_string()
                ),
                ("index.files", "CRYSTALLINE_INDEX_FILES".to_string()),
                ("capture.similar", "CRYSTALLINE_CAPTURE_SIMILAR".to_string()),
                (
                    "evolve.contradictions",
                    "CRYSTALLINE_EVOLVE_CONTRADICTIONS".to_string()
                ),
                ("recall.enabled", "CRYSTALLINE_RECALL_ENABLED".to_string()),
                ("recall.limit", "CRYSTALLINE_RECALL_LIMIT".to_string()),
                (
                    "recall.min_score",
                    "CRYSTALLINE_RECALL_MIN_SCORE".to_string()
                ),
                (
                    "remote.deadline_ms",
                    "CRYSTALLINE_REMOTE_DEADLINE_MS".to_string()
                ),
                ("identity.actor", "CRYSTALLINE_IDENTITY_ACTOR".to_string()),
                (
                    "auth.trusted_header",
                    "CRYSTALLINE_AUTH_TRUSTED_HEADER".to_string()
                ),
                ("auth.anonymous", "CRYSTALLINE_AUTH_ANONYMOUS".to_string()),
                ("auth.mcp", "CRYSTALLINE_AUTH_MCP".to_string()),
                ("auth.oauth", "CRYSTALLINE_AUTH_OAUTH".to_string()),
                ("auth.max_users", "CRYSTALLINE_AUTH_MAX_USERS".to_string()),
                (
                    "auth.proxy_headers",
                    "CRYSTALLINE_AUTH_PROXY_HEADERS".to_string()
                ),
                (
                    "auth.oidc.issuer",
                    "CRYSTALLINE_AUTH_OIDC_ISSUER".to_string()
                ),
                (
                    "auth.oidc.client_id",
                    "CRYSTALLINE_AUTH_OIDC_CLIENT_ID".to_string()
                ),
                (
                    "auth.oidc.client_secret",
                    "CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET".to_string()
                ),
                ("auth.oidc.name", "CRYSTALLINE_AUTH_OIDC_NAME".to_string()),
                (
                    "auth.oidc.scopes",
                    "CRYSTALLINE_AUTH_OIDC_SCOPES".to_string()
                ),
                (
                    "auth.oidc.default_role",
                    "CRYSTALLINE_AUTH_OIDC_DEFAULT_ROLE".to_string()
                ),
                (
                    "auth.oidc.redirect_uri",
                    "CRYSTALLINE_AUTH_OIDC_REDIRECT_URI".to_string()
                ),
                (
                    "auth.login.free_attempts",
                    "CRYSTALLINE_AUTH_LOGIN_FREE_ATTEMPTS".to_string()
                ),
                (
                    "auth.login.max_delay",
                    "CRYSTALLINE_AUTH_LOGIN_MAX_DELAY".to_string()
                ),
                (
                    "auth.invites.managers",
                    "CRYSTALLINE_AUTH_INVITES_MANAGERS".to_string()
                ),
                (
                    "automation.webhook.url",
                    "CRYSTALLINE_AUTOMATION_WEBHOOK_URL".to_string()
                ),
                (
                    "automation.webhook.secret",
                    "CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET".to_string()
                ),
                (
                    "automation.evolve_threshold",
                    "CRYSTALLINE_AUTOMATION_EVOLVE_THRESHOLD".to_string()
                ),
                ("update.check", "CRYSTALLINE_UPDATE_CHECK".to_string()),
                (
                    "update.min_age_hours",
                    "CRYSTALLINE_UPDATE_MIN_AGE_HOURS".to_string()
                ),
                (
                    "reflection.cite_shared",
                    "CRYSTALLINE_REFLECTION_CITE_SHARED".to_string()
                ),
                (
                    "reflection.backup_sources",
                    "CRYSTALLINE_REFLECTION_BACKUP_SOURCES".to_string()
                ),
            ]
        );
    }

    #[test]
    fn reflection_settings_round_trip_and_unset_back_to_nothing() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(cfg.reflection_cite_shared(), CiteShared::On);
        assert_eq!(cfg.reflection_backup_sources(), BackupSources::Full);
        let spec = |key| registry().iter().find(|s| s.key == key).unwrap();
        assert_eq!(
            spec("reflection.cite_shared").display(&cfg),
            ("on".to_string(), true)
        );
        assert_eq!(
            spec("reflection.backup_sources").display(&cfg),
            ("full".to_string(), true)
        );

        apply(&mut cfg, "reflection.cite_shared", "off").unwrap();
        apply(&mut cfg, "reflection.backup_sources", "hold_back").unwrap();
        assert_eq!(cfg.reflection_cite_shared(), CiteShared::Off);
        assert_eq!(cfg.reflection_backup_sources(), BackupSources::HoldBack);
        assert_eq!(
            spec("reflection.backup_sources").display(&cfg),
            ("hold_back".to_string(), false)
        );
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("cite_shared: off"), "{yaml}");
        assert!(yaml.contains("backup_sources: hold_back"), "{yaml}");

        let err = apply(&mut cfg, "reflection.backup_sources", "maybe").unwrap_err();
        assert!(
            err.to_string().contains("full, hold_back or refuse"),
            "{err}"
        );
        let err = apply(&mut cfg, "reflection.cite_shared", "yes").unwrap_err();
        assert!(err.to_string().contains("on or off"), "{err}");

        unset(&mut cfg, "reflection.cite_shared").unwrap();
        unset(&mut cfg, "reflection.backup_sources").unwrap();
        assert_eq!(cfg.reflection, None);
        assert!(is_operator_key("reflection.cite_shared"));
        assert!(is_operator_key("reflection.backup_sources"));
    }

    #[test]
    fn embeddings_acceleration_writes_and_clears_its_block() {
        const KEY: &str = "embeddings.acceleration";
        let spec = find(KEY).unwrap();
        assert!(spec.startup_effective);
        assert!(!spec.operator_only && !spec.secret);
        let mut cfg = GlobalConfig::default();
        assert_eq!(spec.display(&cfg), ("auto".to_string(), true));
        // A chosen default is written, so it can stand over another layer.
        apply(&mut cfg, KEY, "auto").unwrap();
        assert_eq!(spec.display(&cfg), ("auto".to_string(), false));
        assert_eq!(
            serde_json::to_value(&cfg).unwrap()["embeddings"]["acceleration"],
            "auto"
        );
        // `unset` takes the key and leaves the block, which may be somebody's
        // own. The stored document says nothing about such a block.
        unset(&mut cfg, KEY).unwrap();
        assert_eq!(spec.display(&cfg), ("auto".to_string(), true));
        assert_eq!(
            serde_json::to_value(&cfg).unwrap()["embeddings"],
            serde_json::json!({ "provider": "local", "model": "" })
        );
        assert!(
            crate::persisted::document_body(&cfg)
                .unwrap()
                .get("embeddings")
                .is_none()
        );
        // Without a block, `unset` makes none.
        let mut none = GlobalConfig::default();
        unset(&mut none, KEY).unwrap();
        assert_eq!(none.embeddings, None);
        apply(&mut cfg, KEY, "off").unwrap();
        assert!(cfg.acceleration_off());
        assert_eq!(spec.display(&cfg), ("off".to_string(), false));
        let err = apply(&mut cfg, KEY, "fast").unwrap_err().to_string();
        assert_eq!(
            err,
            "embeddings.acceleration must be auto or off, got 'fast'"
        );
        unset(&mut cfg, KEY).unwrap();
        assert!(!cfg.acceleration_off());
        // A block that holds more stays.
        let mut cfg: GlobalConfig =
            serde_yaml_ng::from_str("embeddings:\n  provider: local\n  model: bge-small-en-v1.5\n")
                .unwrap();
        apply(&mut cfg, KEY, "off").unwrap();
        apply(&mut cfg, KEY, "auto").unwrap();
        assert_eq!(cfg.embeddings.as_ref().unwrap().model, "bge-small-en-v1.5");
        assert!(!cfg.acceleration_off());
    }

    #[test]
    fn change_note_is_present_only_for_startup_effective_keys() {
        let no_env = EnvOverlay::default();
        assert!(change_note("domains_root", &no_env).is_none());
        assert!(change_note("github.enabled", &no_env).is_none());
        assert!(change_note("github.poll_secs", &no_env).is_none());
        assert!(change_note("github.api_url", &no_env).is_none());
        assert!(change_note("github.oauth_client_id", &no_env).is_none());
        assert!(change_note("service.read_only", &no_env).is_some());
        assert!(change_note("service.http", &no_env).is_some());
        assert!(change_note("service.ui", &no_env).is_some());
        assert!(change_note("service.api", &no_env).is_some());
        assert!(change_note("service.allowed_hosts", &no_env).is_some());
        assert!(change_note("service.public_url", &no_env).is_some());
        assert!(change_note("service.response_format", &no_env).is_none());
        assert!(change_note("database.backend", &no_env).is_some());
        assert!(change_note("database.url", &no_env).is_some());
        assert!(change_note("embeddings.acceleration", &no_env).is_some());
        assert!(change_note("search.salience_weight", &no_env).is_none());
        assert!(change_note("search.retired_weight", &no_env).is_none());
        assert!(change_note("index.files", &no_env).is_none());
        assert!(change_note("capture.similar", &no_env).is_none());
        assert!(change_note("recall.enabled", &no_env).is_none());
        assert!(change_note("identity.actor", &no_env).is_none());
        // The effective value is snapshotted at engine construction
        // (`Engine::skills_serve`), so a write really does wait for the next
        // start and the note is the honest label on that.
        assert!(change_note("skills.serve", &no_env).is_some());
        assert!(change_note("auth.trusted_header", &no_env).is_some());
        assert!(change_note("auth.anonymous", &no_env).is_some());
        assert!(change_note("auth.max_users", &no_env).is_some());
        assert!(change_note("auth.oidc.issuer", &no_env).is_some());
        assert!(change_note("auth.oidc.client_id", &no_env).is_some());
        assert!(change_note("auth.oidc.client_secret", &no_env).is_some());
        assert!(change_note("auth.oidc.name", &no_env).is_some());
        assert!(change_note("auth.oidc.scopes", &no_env).is_some());
        assert!(change_note("auth.oidc.default_role", &no_env).is_some());
        assert!(change_note("auth.oidc.redirect_uri", &no_env).is_some());
        assert!(change_note("auth.proxy_headers", &no_env).is_some());
        assert!(change_note("github.bogus", &no_env).is_none());
    }

    #[test]
    fn change_note_says_that_the_acceleration_variable_still_wins() {
        let none = EnvOverlay::default();
        const KEY: &str = "embeddings.acceleration";
        let note = change_note_with(KEY, &none, true).unwrap();
        assert!(
            note.contains("CRYSTALLINE_ACCELERATION=off is set and still wins"),
            "{note}"
        );
        for (key, off) in [(KEY, false), ("github.enabled", true)] {
            let note = change_note_with(key, &none, off).unwrap_or_default();
            assert!(!note.contains("CRYSTALLINE_ACCELERATION"), "{key}: {note}");
        }
    }

    #[test]
    fn change_note_flags_an_active_env_override() {
        let overlay =
            EnvOverlay::from_vars([("CRYSTALLINE_GITHUB_ENABLED".to_string(), "true".to_string())])
                .unwrap();
        // A non-startup-effective key gets only the override note.
        let note = change_note("github.enabled", &overlay).unwrap();
        assert!(note.contains("CRYSTALLINE_GITHUB_ENABLED"), "{note}");
        assert!(
            note.contains("takes effect once that variable is removed"),
            "{note}"
        );
        assert!(
            !note.contains("the next time the daemon starts"),
            "github.enabled is not startup-effective: {note}"
        );
    }

    #[test]
    fn change_note_joins_the_startup_and_override_notes() {
        let overlay = EnvOverlay::from_vars([(
            "CRYSTALLINE_SERVICE_READ_ONLY".to_string(),
            "true".to_string(),
        )])
        .unwrap();
        // A startup-effective key that is also env-overridden carries both.
        let note = change_note("service.read_only", &overlay).unwrap();
        assert!(note.contains("the next time the daemon starts"), "{note}");
        assert!(note.contains("CRYSTALLINE_SERVICE_READ_ONLY"), "{note}");
    }

    #[test]
    fn apply_allowed_hosts_parses_and_round_trips() {
        let mut cfg = GlobalConfig::default();
        apply(
            &mut cfg,
            "service.allowed_hosts",
            " muthur.lan, mcp.example.com ",
        )
        .unwrap();
        assert_eq!(
            cfg.service
                .as_ref()
                .and_then(|s| s.allowed_hosts.as_deref()),
            Some(["muthur.lan".to_string(), "mcp.example.com".to_string()].as_slice())
        );
        // effective() joins the list back into the comma-separated form.
        assert_eq!(
            allowed_hosts_effective(&cfg),
            ("muthur.lan,mcp.example.com".to_string(), false)
        );
    }

    #[test]
    fn apply_allowed_hosts_rejects_whitespace_in_a_host() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "service.allowed_hosts", "bad host").unwrap_err();
        assert!(err.0.contains("whitespace"), "{}", err.0);
    }

    #[test]
    fn apply_allowed_hosts_empty_clears_and_drops_the_service_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "service.allowed_hosts", "muthur.lan").unwrap();
        assert!(cfg.service.is_some());
        // Clearing the only set field drops the empty service block entirely,
        // and effective() reports the default (loopback-only).
        apply(&mut cfg, "service.allowed_hosts", "").unwrap();
        assert!(cfg.service.is_none());
        assert_eq!(allowed_hosts_effective(&cfg), (String::new(), true));
    }

    /// The tri-state applies, reports and clears through the registry, and the
    /// two boolean spellings stay accepted so a config, a `configure set` call
    /// or an env override written before the third value existed keeps working.
    #[test]
    fn skills_serve_applies_all_three_values_clears_and_rejects() {
        let mut config = GlobalConfig::default();
        assert_eq!(
            skills_serve_effective(&config),
            ("auto".to_string(), true),
            "the default decides per connection"
        );

        for (value, expected) in [
            ("false", SkillsServe::Never),
            ("true", SkillsServe::Always),
            ("auto", SkillsServe::Auto),
        ] {
            apply(&mut config, "skills.serve", value).unwrap();
            assert_eq!(config.skills_serve(), expected, "set {value}");
            assert_eq!(
                skills_serve_effective(&config),
                (value.to_string(), false),
                "reported back as {value}, no longer the default"
            );
        }

        let err = apply(&mut config, "skills.serve", "yes").unwrap_err();
        assert!(err.to_string().contains("auto, true or false"), "{err}");

        unset(&mut config, "skills.serve").unwrap();
        assert_eq!(skills_serve_effective(&config), ("auto".to_string(), true));
        assert!(
            config.skills.is_none(),
            "clearing the only key in the block drops the block"
        );
    }

    #[test]
    fn response_format_applies_clears_and_rejects() {
        let mut config = GlobalConfig::default();
        // The default is toon, reported as such.
        assert_eq!(
            response_format_effective(&config),
            ("toon".to_string(), true)
        );
        apply(&mut config, "service.response_format", "json").unwrap();
        assert_eq!(config.response_format(), ResponseFormat::Json);
        assert_eq!(
            response_format_effective(&config),
            ("json".to_string(), false)
        );
        apply(&mut config, "service.response_format", "toon").unwrap();
        assert_eq!(config.response_format(), ResponseFormat::Toon);
        assert_eq!(
            response_format_effective(&config),
            ("toon".to_string(), false)
        );
        let err = apply(&mut config, "service.response_format", "yaml").unwrap_err();
        assert!(err.to_string().contains("toon or json"), "{err}");
        unset(&mut config, "service.response_format").unwrap();
        assert_eq!(
            response_format_effective(&config),
            ("toon".to_string(), true)
        );
        // The service block is dropped once its last field clears.
        assert!(config.service.is_none());
    }

    #[test]
    fn apply_github_enabled_happy_path() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "github.enabled", "true").unwrap();
        assert!(cfg.github_enabled());
        apply(&mut cfg, "github.enabled", "false").unwrap();
        assert!(!cfg.github_enabled());
    }

    #[test]
    fn apply_github_enabled_rejects_non_bool() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "github.enabled", "yes").unwrap_err();
        assert!(err.to_string().contains("github.enabled"));
        assert!(err.to_string().contains("yes"));
    }

    /// `github.stacks` is the one collaboration toggle that defaults ON, so
    /// the round trip a test has to pin is the way back: setting it false has
    /// to survive, and clearing it has to land back on true rather than on
    /// the bool default.
    #[test]
    fn apply_github_stacks_round_trips_and_defaults_on() {
        let mut cfg = GlobalConfig::default();
        assert!(cfg.github_stacks(), "stacking is the default");

        apply(&mut cfg, "github.stacks", "false").unwrap();
        assert!(!cfg.github_stacks());
        assert_eq!(cfg.github.as_ref().unwrap().stacks, Some(false));

        apply(&mut cfg, "github.stacks", "true").unwrap();
        assert!(cfg.github_stacks());

        unset(&mut cfg, "github.stacks").unwrap();
        assert!(cfg.github_stacks(), "back to the on default");
        assert!(cfg.github.is_none(), "and the emptied block goes with it");
    }

    #[test]
    fn apply_github_stacks_rejects_non_bool() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "github.stacks", "sometimes").unwrap_err();
        assert!(err.to_string().contains("github.stacks"), "{err}");
        assert!(err.to_string().contains("sometimes"), "{err}");
        assert!(cfg.github.is_none(), "a rejected value must not be written");
    }

    /// The registry is the strict half of the share-identity pair: it stores
    /// only the two words it knows, so a value Crystalline wrote always reads
    /// back as what was set.
    #[test]
    fn apply_github_share_identity_round_trips_and_clears() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(
            cfg.github_share_identity_setting(),
            None,
            "nobody said anything yet"
        );

        apply(&mut cfg, "github.share_identity", "personal").unwrap();
        assert_eq!(
            cfg.github_share_identity_setting(),
            Some(ShareIdentityMode::Personal)
        );
        assert_eq!(
            cfg.github.as_ref().unwrap().share_identity.as_deref(),
            Some("personal")
        );

        apply(&mut cfg, "github.share_identity", "instance").unwrap();
        assert_eq!(
            cfg.github_share_identity_setting(),
            Some(ShareIdentityMode::Instance)
        );

        unset(&mut cfg, "github.share_identity").unwrap();
        assert_eq!(cfg.github_share_identity_setting(), None);
        assert!(cfg.github.is_none(), "and the emptied block goes with it");
    }

    /// The accessor tolerates a hand-edited typo by falling back to
    /// `instance`; a write through the registry does not, and the refusal
    /// names both accepted words so the fix is in the message.
    #[test]
    fn apply_github_share_identity_rejects_anything_but_the_two_words() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "github.share_identity", "sideways").unwrap_err();
        assert!(err.to_string().contains("github.share_identity"), "{err}");
        assert!(err.to_string().contains("instance"), "{err}");
        assert!(err.to_string().contains("personal"), "{err}");
        assert!(err.to_string().contains("sideways"), "{err}");
        assert!(cfg.github.is_none(), "a rejected value must not be written");
    }

    #[test]
    fn apply_github_agent_identity_round_trips_and_empty_clears_it() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(cfg.github_agent_identity(), None);

        apply(&mut cfg, "github.agent_identity", "share-bot").unwrap();
        assert_eq!(cfg.github_agent_identity(), Some("share-bot"));

        // No unset verb reaches every surface, so the empty string is how an
        // agent identity is taken away again.
        apply(&mut cfg, "github.agent_identity", "").unwrap();
        assert_eq!(cfg.github_agent_identity(), None);
        assert!(cfg.github.is_none(), "and the emptied block goes with it");

        apply(&mut cfg, "github.agent_identity", "  share-bot  ").unwrap();
        assert_eq!(
            cfg.github_agent_identity(),
            Some("share-bot"),
            "the stored value is trimmed"
        );

        unset(&mut cfg, "github.agent_identity").unwrap();
        assert_eq!(cfg.github_agent_identity(), None);
        assert!(cfg.github.is_none());
    }

    /// The value names an account whose credential is addressed by name, so
    /// it is held to the same allowlist the token store applies rather than to
    /// "anything without spaces".
    #[test]
    fn apply_github_agent_identity_rejects_a_name_outside_the_account_class() {
        for bad in [
            "Share-Bot",
            "share bot",
            "team/bot",
            "bot:ghes.example",
            "bot\\name",
            &"b".repeat(MAX_IDENTITY_NAME_BYTES + 1),
        ] {
            let mut cfg = GlobalConfig::default();
            let err = apply(&mut cfg, "github.agent_identity", bad).unwrap_err();
            assert!(
                err.to_string().contains("github.agent_identity"),
                "{bad}: {err}"
            );
            assert!(cfg.github.is_none(), "a rejected value must not be written");
        }
    }

    /// The cross-crate agreement this setting rests on: `github.agent_identity`
    /// names an account the token store will have to address, so the setting
    /// accepts a value if and only if
    /// [`crystalline_remote::valid_identity_name`] does. One predicate decides
    /// the character class AND the ceiling; a value that saves here and then
    /// cannot be resolved there is the failure this pins shut.
    #[test]
    fn the_agent_identity_class_is_the_token_stores_own_predicate() {
        let names = [
            "bot",
            "share-bot",
            "share_bot.2",
            "Share-Bot",
            "share bot",
            "team/bot",
            "bot:ghes.example",
            "bot\\name",
            "bot\u{1f}name",
            "",
            "   ",
            &"b".repeat(MAX_IDENTITY_NAME_BYTES),
            &"b".repeat(MAX_IDENTITY_NAME_BYTES + 1),
        ];
        for name in names {
            let mut cfg = GlobalConfig::default();
            let accepted = apply(&mut cfg, "github.agent_identity", name).is_ok();
            // The empty value is the documented way to clear the setting, so it
            // is accepted here while the predicate rejects it; every other value
            // must agree exactly.
            let expected = valid_identity_name(name.trim()) || name.trim().is_empty();
            assert_eq!(accepted, expected, "{name:?}");
        }
    }

    #[test]
    fn apply_github_poll_secs_happy_path() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "github.poll_secs", "120").unwrap();
        assert_eq!(cfg.github.as_ref().unwrap().poll_secs, Some(120));
    }

    #[test]
    fn apply_github_poll_secs_rejects_non_u64() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "github.poll_secs", "soon").unwrap_err();
        assert!(err.to_string().contains("github.poll_secs"));
    }

    #[test]
    fn apply_github_poll_secs_rejects_59() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "github.poll_secs", "59").unwrap_err();
        assert!(err.to_string().contains("60"), "{err}");
        assert!(cfg.github.is_none(), "a rejected value must not be written");
    }

    #[test]
    fn apply_github_poll_secs_accepts_60() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "github.poll_secs", "60").unwrap();
        assert_eq!(cfg.github.as_ref().unwrap().poll_secs, Some(60));
    }

    #[test]
    fn apply_github_api_url_happy_path() {
        let mut cfg = GlobalConfig::default();
        apply(
            &mut cfg,
            "github.api_url",
            "https://github.example.com/api/v3",
        )
        .unwrap();
        assert_eq!(
            cfg.github.as_ref().unwrap().api_url.as_deref(),
            Some("https://github.example.com/api/v3")
        );
    }

    #[test]
    fn apply_github_api_url_rejects_non_http_url() {
        let mut cfg = GlobalConfig::default();
        for bad in [
            "ftp://example.com",
            "example.com",
            "",
            "https://",
            "http:// space",
        ] {
            let err = apply(&mut cfg, "github.api_url", bad);
            assert!(err.is_err(), "expected '{bad}' to be rejected");
        }
    }

    #[test]
    fn apply_github_oauth_client_id_happy_path() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "github.oauth_client_id", "abc123").unwrap();
        assert_eq!(
            cfg.github.as_ref().unwrap().oauth_client_id.as_deref(),
            Some("abc123")
        );
    }

    #[test]
    fn apply_github_oauth_client_id_rejects_empty() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "github.oauth_client_id", "   ").unwrap_err();
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn apply_unknown_key_lists_every_known_key() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "github.bogus", "x").unwrap_err();
        let message = err.to_string();
        assert!(message.contains("github.bogus"));
        for key in known_keys() {
            assert!(message.contains(key), "{message} should list {key}");
        }
    }

    #[test]
    fn unset_unknown_key_also_lists_every_known_key() {
        let mut cfg = GlobalConfig::default();
        let err = unset(&mut cfg, "github.bogus").unwrap_err();
        assert!(err.to_string().contains("github.enabled"));
    }

    #[test]
    fn unset_returns_to_default_and_drops_an_emptied_github_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "github.enabled", "true").unwrap();
        assert!(cfg.github.is_some());

        unset(&mut cfg, "github.enabled").unwrap();
        assert!(
            cfg.github.is_none(),
            "the only set field was cleared, so the block should vanish"
        );
        assert!(!cfg.github_enabled(), "back to the off default");

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("github"),
            "an emptied github block must not round-trip into the yaml: {yaml}"
        );
    }

    #[test]
    fn unset_one_field_keeps_the_block_when_siblings_remain_set() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "github.enabled", "true").unwrap();
        apply(&mut cfg, "github.poll_secs", "90").unwrap();

        unset(&mut cfg, "github.enabled").unwrap();
        assert!(
            cfg.github.is_some(),
            "poll_secs is still set, so the block must survive"
        );
        assert_eq!(cfg.github.as_ref().unwrap().poll_secs, Some(90));

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("poll_secs: 90"), "{yaml}");
        assert!(!yaml.contains("enabled"), "{yaml}");
    }

    #[test]
    fn snapshot_marks_defaults_and_set_values_in_registry_order() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "github.enabled", "true").unwrap();

        let views = snapshot(&cfg, &EnvOverlay::default());
        assert_eq!(views.len(), 56);
        assert_eq!(
            views.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(),
            vec![
                "domains_root",
                "github.enabled",
                "github.stacks",
                "github.share_identity",
                "github.agent_identity",
                "github.poll_secs",
                "github.api_url",
                "github.oauth_client_id",
                "service.read_only",
                "service.http",
                "service.ui",
                "service.api",
                "service.allowed_hosts",
                "service.public_url",
                "service.response_format",
                "skills.serve",
                "database.backend",
                "database.url",
                "database.schema",
                "database.iam_auth",
                "database.iam_region",
                "database.iam_host",
                "embeddings.acceleration",
                "search.salience_weight",
                "search.retired_weight",
                "index.files",
                "capture.similar",
                "evolve.contradictions",
                "recall.enabled",
                "recall.limit",
                "recall.min_score",
                "remote.deadline_ms",
                "identity.actor",
                "auth.trusted_header",
                "auth.anonymous",
                "auth.mcp",
                "auth.oauth",
                "auth.max_users",
                "auth.proxy_headers",
                "auth.oidc.issuer",
                "auth.oidc.client_id",
                "auth.oidc.client_secret",
                "auth.oidc.name",
                "auth.oidc.scopes",
                "auth.oidc.default_role",
                "auth.oidc.redirect_uri",
                "auth.login.free_attempts",
                "auth.login.max_delay",
                "auth.invites.managers",
                "automation.webhook.url",
                "automation.webhook.secret",
                "automation.evolve_threshold",
                "update.check",
                "update.min_age_hours",
                "reflection.cite_shared",
                "reflection.backup_sources",
            ]
        );

        let domains_root = &views[0];
        assert!(
            domains_root.value.ends_with(".crystalline"),
            "{}",
            domains_root.value
        );
        assert_eq!(domains_root.source, SettingSource::Default);

        let enabled = &views[1];
        assert_eq!(enabled.value, "true");
        assert_eq!(enabled.source, SettingSource::Config);
        assert!(!enabled.doc.is_empty());

        // The one GitHub setting whose unset default is on.
        let stacks = &views[2];
        assert_eq!(stacks.value, "true");
        assert_eq!(stacks.source, SettingSource::Default);

        // The default mode is the pre-feature one: the instance token shares.
        let share_identity = &views[3];
        assert_eq!(share_identity.value, "instance");
        assert_eq!(share_identity.source, SettingSource::Default);

        // No agent identity is configured out of the box, so an HTTP-MCP share
        // in personal mode has nothing to run under until someone names one.
        let agent_identity = &views[4];
        assert_eq!(agent_identity.value, "");
        assert_eq!(agent_identity.source, SettingSource::Default);

        let poll_secs = &views[5];
        assert_eq!(poll_secs.value, "300");
        assert_eq!(poll_secs.source, SettingSource::Default);

        let api_url = &views[6];
        assert_eq!(api_url.value, "https://api.github.com");
        assert_eq!(api_url.source, SettingSource::Default);

        let oauth = &views[7];
        assert_eq!(oauth.value, crystalline_remote::GITHUB_CLIENT_ID);
        assert_eq!(oauth.source, SettingSource::Default);

        let read_only = &views[8];
        assert_eq!(read_only.value, "false");
        assert_eq!(read_only.source, SettingSource::Default);

        // The endpoint is on by default, so the effective value nobody set is the
        // loopback address the daemon will actually bind.
        let http = &views[9];
        assert_eq!(http.value, "127.0.0.1:7411");
        assert_eq!(http.source, SettingSource::Default);

        // Both HTTP-surface toggles default to on, so an unconfigured install
        // gets the web UI and the JSON API on that endpoint.
        let ui = &views[10];
        assert_eq!(ui.value, "true");
        assert_eq!(ui.source, SettingSource::Default);

        let api = &views[11];
        assert_eq!(api.value, "true");
        assert_eq!(api.source, SettingSource::Default);

        let allowed_hosts = &views[12];
        assert_eq!(allowed_hosts.value, "");
        assert_eq!(allowed_hosts.source, SettingSource::Default);

        let public_url = &views[13];
        assert_eq!(public_url.value, "");
        assert_eq!(public_url.source, SettingSource::Default);

        let response_format = &views[14];
        assert_eq!(response_format.value, "toon");
        assert_eq!(response_format.source, SettingSource::Default);

        let skills_serve = &views[15];
        assert_eq!(skills_serve.value, "auto");
        assert_eq!(skills_serve.source, SettingSource::Default);

        let backend = &views[16];
        assert_eq!(backend.value, "turso");
        assert_eq!(backend.source, SettingSource::Default);

        let url = &views[17];
        assert_eq!(url.value, "");
        assert_eq!(url.source, SettingSource::Default);

        let schema = &views[18];
        assert_eq!(schema.value, "");
        assert_eq!(schema.source, SettingSource::Default);

        let iam_auth = &views[19];
        assert_eq!(iam_auth.value, "false");
        assert_eq!(iam_auth.source, SettingSource::Default);

        let iam_region = &views[20];
        assert_eq!(iam_region.value, "");
        assert_eq!(iam_region.source, SettingSource::Default);

        let iam_host = &views[21];
        assert_eq!(iam_host.value, "");
        assert_eq!(iam_host.source, SettingSource::Default);

        let acceleration = &views[22];
        assert_eq!(acceleration.key, "embeddings.acceleration");
        assert_eq!(acceleration.value, "auto");
        assert_eq!(acceleration.source, SettingSource::Default);

        let salience_weight = &views[23];
        assert_eq!(salience_weight.value, "0.15");
        assert_eq!(salience_weight.source, SettingSource::Default);

        let retired_weight = &views[24];
        assert_eq!(retired_weight.value, "0.6");
        assert_eq!(retired_weight.source, SettingSource::Default);

        let index_files = &views[25];
        assert_eq!(index_files.value, "true");
        assert_eq!(index_files.source, SettingSource::Default);

        let capture_similar = &views[26];
        assert_eq!(capture_similar.value, "true");
        assert_eq!(capture_similar.source, SettingSource::Default);

        let contradictions = &views[27];
        assert_eq!(contradictions.key, "evolve.contradictions");
        assert_eq!(contradictions.value, "off");
        assert_eq!(contradictions.source, SettingSource::Default);

        let recall_enabled = &views[28];
        assert_eq!(recall_enabled.value, "true");
        assert_eq!(recall_enabled.source, SettingSource::Default);

        let recall_limit = &views[29];
        assert_eq!(recall_limit.value, "3");
        assert_eq!(recall_limit.source, SettingSource::Default);

        let recall_min_score = &views[30];
        assert_eq!(recall_min_score.value, "0.69");
        assert_eq!(recall_min_score.source, SettingSource::Default);

        let identity_actor = &views[32];
        assert_eq!(identity_actor.value, "");
        assert_eq!(identity_actor.source, SettingSource::Default);

        let trusted_header = &views[33];
        assert_eq!(trusted_header.value, "");
        assert_eq!(trusted_header.source, SettingSource::Default);

        let anonymous = &views[34];
        assert_eq!(anonymous.value, "false");
        assert_eq!(anonymous.source, SettingSource::Default);
    }

    #[test]
    fn snapshot_marks_an_env_overridden_key_and_shows_the_env_value() {
        // The file turns github.enabled off; the environment turns it on. The
        // snapshot must show the effective (env) value and mark its source Env,
        // while a key the environment does not touch keeps its file source.
        let mut file = GlobalConfig::default();
        apply(&mut file, "github.enabled", "false").unwrap();
        apply(&mut file, "github.poll_secs", "120").unwrap();

        let overlay =
            EnvOverlay::from_vars([("CRYSTALLINE_GITHUB_ENABLED".to_string(), "true".to_string())])
                .unwrap();
        let views = snapshot(&file, &overlay);

        let enabled = views.iter().find(|v| v.key == "github.enabled").unwrap();
        assert_eq!(enabled.value, "true", "the effective env value is shown");
        assert_eq!(enabled.source, SettingSource::Env);

        let poll = views.iter().find(|v| v.key == "github.poll_secs").unwrap();
        assert_eq!(poll.value, "120");
        assert_eq!(poll.source, SettingSource::Config, "the file value stands");
    }

    // --- service.read_only ---------------------------------------------------------

    #[test]
    fn apply_service_read_only_happy_path() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "service.read_only", "true").unwrap();
        assert!(cfg.read_only());
        apply(&mut cfg, "service.read_only", "false").unwrap();
        assert!(!cfg.read_only());
    }

    #[test]
    fn apply_service_read_only_rejects_non_bool() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "service.read_only", "yes").unwrap_err();
        assert!(err.to_string().contains("service.read_only"));
    }

    #[test]
    fn unset_service_read_only_drops_an_emptied_service_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "service.read_only", "true").unwrap();
        assert!(cfg.service.is_some());

        unset(&mut cfg, "service.read_only").unwrap();
        assert!(
            cfg.service.is_none(),
            "the only set field was cleared, so the block should vanish"
        );
        assert!(!cfg.read_only());

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("service"),
            "an emptied service block must not round-trip into the yaml: {yaml}"
        );
    }

    // --- service.ui and service.api ------------------------------------------

    #[test]
    fn apply_service_ui_and_api_happy_path() {
        let mut cfg = GlobalConfig::default();
        assert!(cfg.ui_enabled(), "absent means the UI is served");
        assert!(cfg.api_enabled(), "absent means the API is served");

        apply(&mut cfg, "service.ui", "false").unwrap();
        assert!(!cfg.ui_enabled());
        assert!(cfg.api_enabled(), "the UI toggle leaves the API alone");

        apply(&mut cfg, "service.ui", "true").unwrap();
        apply(&mut cfg, "service.api", "false").unwrap();
        assert!(!cfg.api_enabled());
        assert!(
            !cfg.ui_enabled(),
            "a UI without its API is a dead shell, so the API toggle takes it down too"
        );
    }

    #[test]
    fn apply_service_ui_and_api_reject_non_bool() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "service.ui", "yes").unwrap_err();
        assert!(err.to_string().contains("service.ui must be true or false"));
        let err = apply(&mut cfg, "service.api", "on").unwrap_err();
        assert!(
            err.to_string()
                .contains("service.api must be true or false")
        );
    }

    #[test]
    fn effective_reports_the_ui_and_api_defaults_and_a_set_value() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(ui_effective(&cfg), ("true".to_string(), true));
        assert_eq!(api_effective(&cfg), ("true".to_string(), true));

        apply(&mut cfg, "service.api", "false").unwrap();
        assert_eq!(api_effective(&cfg), ("false".to_string(), false));
        assert_eq!(
            ui_effective(&cfg),
            ("false".to_string(), true),
            "the UI is off because the API is, but the ui key itself is untouched"
        );
    }

    #[test]
    fn unset_service_ui_and_api_drop_an_emptied_service_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "service.ui", "false").unwrap();
        apply(&mut cfg, "service.api", "false").unwrap();
        assert!(cfg.service.is_some());

        unset(&mut cfg, "service.ui").unwrap();
        assert!(
            cfg.service.is_some(),
            "service.api is still set, so the block must survive"
        );
        unset(&mut cfg, "service.api").unwrap();
        assert!(
            cfg.service.is_none(),
            "the last set field was cleared, so the block should vanish"
        );
        assert!(cfg.ui_enabled());
        assert!(cfg.api_enabled());

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("service"),
            "an emptied service block must not round-trip into the yaml: {yaml}"
        );
    }

    // --- service.http ----------------------------------------------------------

    #[test]
    fn apply_service_http_accepts_bool_spellings_and_an_address() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "service.http", "true").unwrap();
        assert_eq!(
            cfg.service.as_ref().unwrap().http,
            Some(HttpSetting::Enabled(true))
        );

        apply(&mut cfg, "service.http", "false").unwrap();
        assert_eq!(
            cfg.service.as_ref().unwrap().http,
            Some(HttpSetting::Enabled(false))
        );

        apply(&mut cfg, "service.http", "127.0.0.1:7411").unwrap();
        assert_eq!(
            cfg.service.as_ref().unwrap().http,
            Some(HttpSetting::Address("127.0.0.1:7411".to_string()))
        );
    }

    /// `config show` reports what the daemon will actually do, so an untouched
    /// config reads as the loopback address the endpoint now opens by default -
    /// still flagged as the default, because nobody set it. `false` is the
    /// opt-out and reads as itself.
    #[test]
    fn service_http_effective_reports_the_loopback_default_when_unset() {
        let cfg = GlobalConfig::default();
        assert_eq!(
            http_effective(&cfg),
            ("127.0.0.1:7411".to_string(), true),
            "an unset service.http serves the loopback default"
        );

        let mut off = GlobalConfig::default();
        apply(&mut off, "service.http", "false").unwrap();
        assert_eq!(http_effective(&off), ("false".to_string(), false));

        let mut addr = GlobalConfig::default();
        apply(&mut addr, "service.http", "0.0.0.0:7411").unwrap();
        assert_eq!(http_effective(&addr), ("0.0.0.0:7411".to_string(), false));

        // `true` binds the very address the unset case does, so it reports the
        // address rather than the word: same endpoint, one spelling of it.
        let mut on = GlobalConfig::default();
        apply(&mut on, "service.http", "true").unwrap();
        assert_eq!(http_effective(&on), ("127.0.0.1:7411".to_string(), false));
    }

    #[test]
    fn apply_service_http_rejects_whitespace_and_non_addresses() {
        let mut cfg = GlobalConfig::default();
        for bad in ["", "yes", "127.0.0.1 7411", "localhost"] {
            let err = apply(&mut cfg, "service.http", bad);
            assert!(err.is_err(), "expected '{bad}' to be rejected");
        }
    }

    #[test]
    fn unset_service_http_drops_an_emptied_service_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "service.http", "true").unwrap();
        unset(&mut cfg, "service.http").unwrap();
        assert!(cfg.service.is_none());

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!yaml.contains("service"), "{yaml}");
    }

    #[test]
    fn service_block_survives_when_a_sibling_field_remains_set() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "service.read_only", "true").unwrap();
        apply(&mut cfg, "service.http", "true").unwrap();

        unset(&mut cfg, "service.http").unwrap();
        assert!(
            cfg.service.is_some(),
            "read_only is still set, so the block must survive"
        );
        assert!(cfg.read_only());
    }

    // --- service.public_url --------------------------------------------------------

    #[test]
    fn service_public_url_round_trips_and_unsets_back_to_nothing() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "service.public_url", "https://kb.example.com/").unwrap();
        assert_eq!(
            service_public_url_effective(&cfg),
            ("https://kb.example.com".to_string(), false),
            "the stored value is the origin, so the trailing slash is gone"
        );
        assert_eq!(cfg.service_public_url(), Some("https://kb.example.com"));

        unset(&mut cfg, "service.public_url").unwrap();
        assert_eq!(service_public_url_effective(&cfg), (String::new(), true));
        assert!(
            cfg.service.is_none(),
            "the block it was the only member of goes with it"
        );
    }

    /// One spelling reaches every reader of the key: the origin in its ascii
    /// spelling, plus the path with one trailing slash taken off.
    #[test]
    fn service_public_url_is_stored_as_its_origin_and_path() {
        for (written, stored) in [
            ("https://KB.Example.com:443/", "https://kb.example.com"),
            ("http://127.0.0.1:7411", "http://127.0.0.1:7411"),
            ("http://[::1]:7411/", "http://[::1]:7411"),
            (
                "https://Example.com/crystalline/",
                "https://example.com/crystalline",
            ),
            (
                "https://example.com:8443/team/kb",
                "https://example.com:8443/team/kb",
            ),
        ] {
            let mut cfg = GlobalConfig::default();
            apply(&mut cfg, "service.public_url", written).unwrap();
            assert_eq!(
                cfg.service_public_url(),
                Some(stored),
                "{written} is stored as {stored}"
            );
        }
    }

    #[test]
    fn service_public_url_refuses_what_a_browser_cannot_open() {
        for bad in [
            "kb.example.com",
            "ftp://kb.example.com",
            "http://0.0.0.0:7411",
            "http://[::]:7411",
            "https://user:pw@kb.example.com",
            "https://kb.example.com/?x=1",
            "https://kb.example.com/#top",
        ] {
            let mut cfg = GlobalConfig::default();
            let err = apply(&mut cfg, "service.public_url", bad)
                .expect_err("expected '{bad}' to be refused");
            assert!(err.to_string().contains("service.public_url"), "{err}");
            assert_eq!(cfg.service_public_url(), None);
        }
    }

    #[test]
    fn service_public_url_refuses_each_unusable_path_with_its_sentence() {
        for (bad, phrase) in [
            ("https://kb.example/a//b", "empty segment"),
            ("https://kb.example/a/../b", "'..' segment"),
            ("https://kb.example/Crystalline", "lower-case letters"),
            ("https://kb.example/a%20b", "lower-case letters"),
            ("https://kb.example/api", "cannot start with 'api'"),
            ("https://kb.example/d/team", "cannot start with 'd'"),
            // A url parser reads it as '/', so this would land on the root.
            ("https://kb.example\\kb", "backslash"),
            ("https://kb.example/kb\\team", "backslash"),
        ] {
            let mut cfg = GlobalConfig::default();
            let err = apply(&mut cfg, "service.public_url", bad)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("service.public_url") && err.contains(phrase),
                "{bad}: {err}"
            );
            assert_eq!(cfg.service_public_url(), None);
        }
    }

    #[test]
    fn a_hand_edited_public_url_keeps_its_path_through_the_load() {
        let mut cfg = GlobalConfig {
            service: Some(ServiceConfig {
                public_url: Some("https://Example.com/crystalline/".to_string()),
                ..ServiceConfig::default()
            }),
            ..GlobalConfig::default()
        };
        drop_unusable_public_url(&mut cfg);
        assert_eq!(
            cfg.service_public_url(),
            Some("https://example.com/crystalline")
        );
        assert_eq!(base_path(&cfg).as_str(), "/crystalline");

        cfg.service.as_mut().unwrap().public_url = Some("https://example.com/api".to_string());
        drop_unusable_public_url(&mut cfg);
        assert_eq!(
            cfg.service_public_url(),
            None,
            "a reserved first segment is dropped"
        );
        assert!(base_path(&cfg).is_root());
    }

    // --- database.backend ----------------------------------------------------------

    #[test]
    fn apply_database_backend_happy_path() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "database.backend", "postgres").unwrap();
        assert_eq!(
            cfg.database.as_ref().unwrap().backend,
            DatabaseBackend::Postgres
        );
    }

    #[test]
    fn apply_database_backend_rejects_unknown_backend() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "database.backend", "mysql").unwrap_err();
        assert!(err.to_string().contains("database.backend"));
        assert!(err.to_string().contains("mysql"));
    }

    #[test]
    fn apply_database_backend_does_not_validate_against_url() {
        // Setting a postgres backend with no url must succeed at this layer;
        // the combined check happens at store-factory time.
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "database.backend", "postgres").unwrap();
        assert_eq!(cfg.database.as_ref().unwrap().url, None);
    }

    #[test]
    fn unset_database_backend_drops_an_emptied_database_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "database.backend", "postgres").unwrap();
        assert!(cfg.database.is_some());

        unset(&mut cfg, "database.backend").unwrap();
        assert!(
            cfg.database.is_none(),
            "the only set field was cleared, so the block should vanish"
        );

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("database"),
            "an emptied database block must not round-trip into the yaml: {yaml}"
        );
    }

    // --- index.files ----------------------------------------------------------

    #[test]
    fn apply_index_files_happy_path_and_unset_drops_the_block() {
        let mut cfg = GlobalConfig::default();
        assert!(cfg.index_files(), "generation is on by default");
        apply(&mut cfg, "index.files", "false").unwrap();
        assert!(!cfg.index_files());
        assert_eq!(index_files_effective(&cfg), ("false".to_string(), false));

        unset(&mut cfg, "index.files").unwrap();
        assert!(cfg.index.is_none(), "the emptied index block must vanish");
        assert!(cfg.index_files());

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!yaml.contains("index"), "{yaml}");
    }

    #[test]
    fn apply_index_files_rejects_non_bool() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "index.files", "sometimes").unwrap_err();
        assert!(err.to_string().contains("index.files"), "{err}");
        assert!(cfg.index.is_none(), "a rejected value must not be written");
    }

    // --- capture.similar --------------------------------------------------------

    #[test]
    fn capture_similar_round_trips_and_defaults_on() {
        let mut cfg = GlobalConfig::default();
        assert!(cfg.capture_similar(), "absent means on");
        apply(&mut cfg, "capture.similar", "false").unwrap();
        assert!(!cfg.capture_similar());
        let (value, is_default) = capture_similar_effective(&cfg);
        assert_eq!((value.as_str(), is_default), ("false", false));
        assert!(apply(&mut cfg, "capture.similar", "maybe").is_err());
        unset(&mut cfg, "capture.similar").unwrap();
        assert!(cfg.capture.is_none(), "an unset block is dropped whole");
        assert!(cfg.capture_similar());
    }

    // --- evolve.contradictions ----------------------------------------------

    #[test]
    fn evolve_contradictions_takes_a_profile_or_off_and_refuses_the_rest() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(cfg.evolve_contradictions(), "off", "absent means off");
        let err = apply(&mut cfg, "evolve.contradictions", "maybe")
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "evolve.contradictions must be off or full, got 'maybe'"
        );
        // The two profiles a development build had are refused like any
        // other unknown value, naming what is accepted.
        for removed in ["light", "english-only", "English-Only"] {
            let err = apply(&mut cfg, "evolve.contradictions", removed)
                .unwrap_err()
                .to_string();
            assert_eq!(
                err,
                format!("evolve.contradictions must be off or full, got '{removed}'")
            );
            assert_eq!(cfg.evolve, None, "a refused value writes nothing");
        }
        // An explicit off is written, so a later default never overrides it.
        apply(&mut cfg, "evolve.contradictions", "off").unwrap();
        assert_eq!(
            evolve_contradictions_effective(&cfg),
            ("off".to_string(), false)
        );
        let got = apply(&mut cfg, "evolve.contradictions", "full");
        if crystalline_index::nli::LOCAL_NLI_AVAILABLE {
            got.unwrap();
            assert_eq!(cfg.evolve_contradictions(), "full");
        } else {
            assert_eq!(
                got.unwrap_err().to_string(),
                crystalline_index::nli::NLI_FEATURE_MISSING
            );
        }
        unset(&mut cfg, "evolve.contradictions").unwrap();
        assert_eq!(
            cfg.evolve, None,
            "an unset key leaves no empty evolve block"
        );
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!yaml.contains("evolve"), "{yaml}");
    }

    // --- update.* ----------------------------------------------------------

    #[test]
    fn update_check_defaults_off() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(update_check_effective(&cfg), ("false".to_string(), true));
        apply(&mut cfg, "update.check", " true ").unwrap();
        assert_eq!(update_check_effective(&cfg), ("true".to_string(), false));
        assert!(apply(&mut cfg, "update.check", "maybe").is_err());
        unset(&mut cfg, "update.check").unwrap();
        assert_eq!(cfg.update, None);
        assert!(!cfg.update_check_enabled());
    }

    #[test]
    fn min_age_hours_defaults_to_24() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(
            update_min_age_hours_effective(&cfg),
            ("24".to_string(), true)
        );
        apply(&mut cfg, "update.min_age_hours", "0").unwrap();
        assert_eq!(cfg.update_min_age_hours(), 0);
        apply(&mut cfg, "update.min_age_hours", "720").unwrap();
        assert_eq!(cfg.update_min_age_hours(), 720);
        unset(&mut cfg, "update.min_age_hours").unwrap();
        assert_eq!(cfg.update, None);
        assert_eq!(cfg.update_min_age_hours(), 24);
        // A hand-edited file past the bound reads as the bound.
        cfg.update = Some(crystalline_core::config::UpdateConfig {
            check: None,
            min_age_hours: Some(100_000),
        });
        assert_eq!(cfg.update_min_age_hours(), 720);
    }

    #[test]
    fn min_age_hours_refuses_a_negative_or_text_value() {
        let mut cfg = GlobalConfig::default();
        for bad in ["-1", "+5", "soon", "1.5", "", "721", "99999999999"] {
            let err = apply(&mut cfg, "update.min_age_hours", bad).unwrap_err();
            assert!(
                err.to_string().contains("between 0 and 720"),
                "{bad}: {err}"
            );
        }
        assert_eq!(cfg.update, None);
    }

    // --- recall.* ----------------------------------------------------------

    #[test]
    fn recall_keys_round_trip_and_unset_back_to_defaults() {
        let mut cfg = GlobalConfig::default();

        apply(&mut cfg, "recall.enabled", "false").unwrap();
        apply(&mut cfg, "recall.limit", "4").unwrap();
        apply(&mut cfg, "recall.min_score", "0.7").unwrap();

        assert_eq!(recall_enabled_effective(&cfg), ("false".to_string(), false));
        assert_eq!(recall_limit_effective(&cfg), ("4".to_string(), false));
        assert_eq!(recall_min_score_effective(&cfg), ("0.7".to_string(), false));

        unset(&mut cfg, "recall.enabled").unwrap();
        unset(&mut cfg, "recall.limit").unwrap();
        unset(&mut cfg, "recall.min_score").unwrap();

        assert_eq!(recall_enabled_effective(&cfg), ("true".to_string(), true));
        assert_eq!(recall_limit_effective(&cfg), ("3".to_string(), true));
        assert_eq!(recall_min_score_effective(&cfg), ("0.69".to_string(), true));
        assert!(cfg.recall.is_none(), "an unset block is dropped whole");
    }

    #[test]
    fn recall_limit_and_min_score_refuse_out_of_range() {
        let mut cfg = GlobalConfig::default();

        for value in ["0", "6", "x"] {
            let err = apply(&mut cfg, "recall.limit", value).unwrap_err();
            assert!(err.to_string().contains("recall.limit"), "{err}");
        }
        assert!(cfg.recall.is_none(), "every rejected value must not write");

        for value in ["-0.1", "1.5", "nan"] {
            let err = apply(&mut cfg, "recall.min_score", value).unwrap_err();
            assert!(err.to_string().contains("recall.min_score"), "{err}");
        }
        assert!(cfg.recall.is_none(), "every rejected value must not write");
    }

    // --- domains_root ----------------------------------------------------------

    #[test]
    fn apply_domains_root_happy_path() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "domains_root", "/srv/knowledge").unwrap();
        assert_eq!(
            cfg.domains_root.as_deref(),
            Some(std::path::Path::new("/srv/knowledge"))
        );
        assert_eq!(cfg.domains_root().display().to_string(), "/srv/knowledge");
    }

    #[test]
    fn apply_domains_root_rejects_empty() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "domains_root", "   ").unwrap_err();
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn unset_domains_root_returns_to_default() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "domains_root", "/srv/knowledge").unwrap();
        unset(&mut cfg, "domains_root").unwrap();
        assert!(cfg.domains_root.is_none());
        // Back to the built-in default, not empty.
        assert!(
            cfg.domains_root()
                .display()
                .to_string()
                .ends_with(".crystalline"),
            "{}",
            cfg.domains_root().display()
        );

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!yaml.contains("domains_root"), "{yaml}");
    }

    // --- database.url ----------------------------------------------------------

    #[test]
    fn apply_database_url_happy_path() {
        let mut cfg = GlobalConfig::default();
        apply(
            &mut cfg,
            "database.url",
            "postgres://u:p@db:5432/crystalline",
        )
        .unwrap();
        assert_eq!(
            cfg.database.as_ref().unwrap().url.as_deref(),
            Some("postgres://u:p@db:5432/crystalline")
        );
    }

    #[test]
    fn apply_database_url_rejects_empty() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "database.url", "   ").unwrap_err();
        assert!(err.to_string().contains("empty"));
    }

    #[test]
    fn unset_database_url_drops_an_emptied_database_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "database.url", "/tmp/custom.db").unwrap();
        unset(&mut cfg, "database.url").unwrap();
        assert!(cfg.database.is_none());

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!yaml.contains("database"), "{yaml}");
    }

    #[test]
    fn the_iam_keys_set_and_unset_and_drop_an_emptied_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "database.iam_auth", "true").unwrap();
        apply(&mut cfg, "database.iam_region", "eu-central-1").unwrap();
        apply(
            &mut cfg,
            "database.iam_host",
            "kb.cluster-abc.eu-central-1.rds.amazonaws.com:5432",
        )
        .unwrap();
        let db = cfg.database.clone().unwrap();
        assert_eq!(db.iam_auth, Some(true));
        assert_eq!(db.iam_region.as_deref(), Some("eu-central-1"));
        assert_eq!(
            db.iam_host.as_deref(),
            Some("kb.cluster-abc.eu-central-1.rds.amazonaws.com:5432")
        );
        for key in ["database.iam_auth", "database.iam_region"] {
            unset(&mut cfg, key).unwrap();
            assert!(cfg.database.is_some(), "{key}: iam_host is still set");
        }
        unset(&mut cfg, "database.iam_host").unwrap();
        assert!(cfg.database.is_none());
    }

    #[test]
    fn the_iam_keys_refuse_values_that_are_no_bool_region_or_host() {
        let mut cfg = GlobalConfig::default();
        for (key, value) in [
            ("database.iam_auth", "yes"),
            ("database.iam_region", ""),
            ("database.iam_region", "EU Central"),
            ("database.iam_host", "postgres://kb.example"),
            ("database.iam_host", "kb.example:99999"),
        ] {
            let err = apply(&mut cfg, key, value).unwrap_err();
            assert!(err.to_string().contains(key), "{key}={value}: {err}");
        }
        assert!(cfg.database.is_none());
    }

    #[test]
    fn database_block_survives_when_a_sibling_field_remains_set() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "database.backend", "postgres").unwrap();
        apply(&mut cfg, "database.url", "postgres://db/crystalline").unwrap();

        unset(&mut cfg, "database.url").unwrap();
        assert!(
            cfg.database.is_some(),
            "backend is still set, so the block must survive"
        );
        assert_eq!(
            cfg.database.as_ref().unwrap().backend,
            DatabaseBackend::Postgres
        );
    }

    #[test]
    fn database_block_survives_when_only_the_backend_is_unset() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "database.backend", "postgres").unwrap();
        apply(&mut cfg, "database.url", "postgres://db/crystalline").unwrap();

        unset(&mut cfg, "database.backend").unwrap();
        let database = cfg.database.as_ref().expect("url keeps the block alive");
        assert_eq!(database.backend, DatabaseBackend::Turso);
        assert_eq!(database.url.as_deref(), Some("postgres://db/crystalline"));
    }

    // --- auth.trusted_header ----------------------------------------------------

    #[test]
    fn apply_auth_trusted_header_happy_path() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(
            cfg.auth_trusted_header(),
            None,
            "the feature is off by default"
        );
        apply(&mut cfg, "auth.trusted_header", " X-Forwarded-User ").unwrap();
        assert_eq!(cfg.auth_trusted_header(), Some("X-Forwarded-User"));
        assert_eq!(
            trusted_header_effective(&cfg),
            ("X-Forwarded-User".to_string(), false)
        );
    }

    #[test]
    fn apply_auth_trusted_header_rejects_empty_and_whitespace() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "auth.trusted_header", "   ").unwrap_err();
        assert!(err.to_string().contains("empty"), "{err}");
        let err = apply(&mut cfg, "auth.trusted_header", "X-Forwarded User").unwrap_err();
        assert!(err.to_string().contains("whitespace"), "{err}");
        assert!(cfg.auth.is_none(), "a rejected value must not be written");
    }

    /// A value HTTP does not allow as a header name is refused here, where the
    /// operator typed it. Accepting it would store a setting the served API
    /// cannot parse, and the HTTP endpoint would then refuse to come up at the
    /// next start with nothing pointing back at this command.
    #[test]
    fn apply_auth_trusted_header_rejects_an_invalid_header_name() {
        let mut cfg = GlobalConfig::default();
        for bad in [
            "X-User:",
            "X-User@host",
            "user/name",
            "(remote-user)",
            "\"x\"",
        ] {
            let err = apply(&mut cfg, "auth.trusted_header", bad).unwrap_err();
            assert!(
                err.to_string().contains("valid HTTP header name"),
                "{bad:?} must be refused as a header name, got: {err}"
            );
            assert!(
                cfg.auth.is_none(),
                "a rejected value must not be written: {bad:?}"
            );
        }

        // The shapes a proxy actually sets, including the punctuation a token
        // does allow, are all accepted.
        for good in [
            "X-Forwarded-User",
            "remote-user",
            "Remote_User",
            "X-User.Id",
        ] {
            apply(&mut cfg, "auth.trusted_header", good).unwrap();
            assert_eq!(cfg.auth_trusted_header(), Some(good));
        }
    }

    /// `auth.invites.managers` is a true/false key, off by default, and
    /// unsetting it leaves the file as it was before.
    #[test]
    fn auth_invites_managers_round_trips_and_drops_its_block() {
        let mut cfg = GlobalConfig::default();
        assert!(!cfg.auth_invites_managers());
        assert_eq!(
            invites_managers_effective(&cfg),
            ("false".to_string(), true)
        );
        apply(&mut cfg, "auth.invites.managers", "true").unwrap();
        assert!(cfg.auth_invites_managers());
        assert_eq!(
            invites_managers_effective(&cfg),
            ("true".to_string(), false)
        );
        let err = apply(&mut cfg, "auth.invites.managers", "yes").unwrap_err();
        assert!(err.to_string().contains("true or false"), "{err}");
        assert!(
            cfg.auth_invites_managers(),
            "a refused value changes nothing"
        );
        unset(&mut cfg, "auth.invites.managers").unwrap();
        assert!(cfg.auth.is_none(), "the emptied blocks go");
    }

    #[test]
    fn unset_auth_trusted_header_drops_an_emptied_auth_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "auth.trusted_header", "X-Forwarded-User").unwrap();
        assert!(cfg.auth.is_some());

        unset(&mut cfg, "auth.trusted_header").unwrap();
        assert!(
            cfg.auth.is_none(),
            "the only set field was cleared, so the block should vanish"
        );
        assert_eq!(cfg.auth_trusted_header(), None);

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("auth"),
            "an emptied auth block must not round-trip into the yaml: {yaml}"
        );
    }

    // --- auth.anonymous ---------------------------------------------------------

    #[test]
    fn apply_auth_anonymous_happy_path() {
        let mut cfg = GlobalConfig::default();
        assert!(!cfg.auth_anonymous(), "anonymous access is off by default");
        apply(&mut cfg, "auth.anonymous", "true").unwrap();
        assert!(cfg.auth_anonymous());
        apply(&mut cfg, "auth.anonymous", "false").unwrap();
        assert!(!cfg.auth_anonymous());
        assert_eq!(anonymous_effective(&cfg), ("false".to_string(), false));
    }

    #[test]
    fn auth_anonymous_rejects_non_bool() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "auth.anonymous", "yes").unwrap_err();
        assert!(err.to_string().contains("must be true or false"), "{err}");
        assert!(cfg.auth.is_none(), "a rejected value must not be written");
    }

    #[test]
    fn unset_auth_anonymous_drops_an_emptied_auth_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "auth.anonymous", "true").unwrap();
        assert!(cfg.auth.is_some());

        unset(&mut cfg, "auth.anonymous").unwrap();
        assert!(
            cfg.auth.is_none(),
            "the only set field was cleared, so the block should vanish"
        );
        assert!(!cfg.auth_anonymous());

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("auth"),
            "an emptied auth block must not round-trip into the yaml: {yaml}"
        );
    }

    #[test]
    fn auth_block_survives_when_a_sibling_field_remains_set() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "auth.trusted_header", "X-Forwarded-User").unwrap();
        apply(&mut cfg, "auth.anonymous", "true").unwrap();

        unset(&mut cfg, "auth.anonymous").unwrap();
        assert!(
            cfg.auth.is_some(),
            "trusted_header is still set, so the block must survive"
        );
        assert_eq!(cfg.auth_trusted_header(), Some("X-Forwarded-User"));
        assert!(!cfg.auth_anonymous());
    }

    // --- auth.mcp -----------------------------------------------------------

    #[test]
    fn auth_mcp_round_trips_and_defaults_by_the_bind() {
        let mut config = GlobalConfig::default();
        apply(&mut config, "auth.mcp", "true").unwrap();
        assert_eq!(config.auth_mcp_setting(), Some(true));
        assert_eq!(mcp_effective(&config), ("true".to_string(), false));
        unset(&mut config, "auth.mcp").unwrap();
        assert_eq!(config.auth_mcp_setting(), None);
        // Unset on the loopback default is off, on a reachable bind on.
        assert_eq!(mcp_effective(&config), ("false".to_string(), true));
        apply(&mut config, "service.http", "0.0.0.0:7411").unwrap();
        assert_eq!(mcp_effective(&config), ("true".to_string(), true));
        assert_eq!(oauth_effective(&config), ("true".to_string(), true));
    }

    // --- auth.proxy_headers ---------------------------------------------------

    #[test]
    fn proxy_headers_round_trips_and_defaults_off() {
        let mut config = GlobalConfig::default();
        assert!(
            !config.auth_proxy_headers(),
            "trust-the-proxy is off unless an operator turns it on"
        );
        apply(&mut config, "auth.proxy_headers", "true").unwrap();
        assert!(config.auth_proxy_headers());
        assert_eq!(
            proxy_headers_effective(&config),
            ("true".to_string(), false)
        );
        unset(&mut config, "auth.proxy_headers").unwrap();
        assert!(!config.auth_proxy_headers());
        assert!(
            config.auth.is_none(),
            "the block this key created goes with it"
        );
    }

    #[test]
    fn proxy_headers_refuses_anything_but_a_boolean() {
        let mut config = GlobalConfig::default();
        let err = apply(&mut config, "auth.proxy_headers", "yes").unwrap_err();
        assert!(err.to_string().contains("true or false"), "{err}");
        assert!(config.auth.is_none(), "a rejected value is not written");
    }

    /// The teaching text is the feature here as much as the flag is: an
    /// operator who turns this on is trusting every header their proxy does
    /// not strip, and the doc string has to say so where they read it.
    #[test]
    fn proxy_headers_teaches_the_trust_boundary() {
        let spec = find("auth.proxy_headers").unwrap();
        assert!(
            spec.startup_effective,
            "resolved once, like the other modes"
        );
        assert!(!spec.secret);
        assert!(matches!(spec.kind, SettingKind::Bool));
        for phrase in [
            "Remote-User",
            "Remote-Name",
            "Remote-Email",
            "Remote-Groups",
            "ONLY safe",
            "unreachable except through",
            "strips",
        ] {
            assert!(
                spec.doc.contains(phrase),
                "the doc must teach the trust boundary, missing '{phrase}': {}",
                spec.doc
            );
        }
    }

    // --- auth.max_users -----------------------------------------------------------

    #[test]
    fn apply_auth_max_users_happy_path() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(cfg.auth_max_users(), 100, "the default cap is 100");
        apply(&mut cfg, "auth.max_users", "50").unwrap();
        assert_eq!(cfg.auth_max_users(), 50);
        assert_eq!(max_users_effective(&cfg), ("50".to_string(), false));
    }

    #[test]
    fn auth_max_users_rejects_zero_and_non_numbers() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "auth.max_users", "0").unwrap_err();
        assert!(err.to_string().contains("at least 1"), "{err}");
        assert!(cfg.auth.is_none(), "a rejected value must not be written");

        let err = apply(&mut cfg, "auth.max_users", "many").unwrap_err();
        assert!(err.to_string().contains("positive integer"), "{err}");
        assert!(cfg.auth.is_none(), "a rejected value must not be written");
    }

    #[test]
    fn unset_auth_max_users_restores_the_default_and_drops_an_emptied_auth_block() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "auth.max_users", "50").unwrap();
        assert!(cfg.auth.is_some());

        unset(&mut cfg, "auth.max_users").unwrap();
        assert!(
            cfg.auth.is_none(),
            "the only set field was cleared, so the block should vanish"
        );
        assert_eq!(cfg.auth_max_users(), 100);
        assert_eq!(max_users_effective(&cfg), ("100".to_string(), true));

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("auth"),
            "an emptied auth block must not round-trip into the yaml: {yaml}"
        );
    }

    // --- auth.login.* -------------------------------------------------------

    /// Both throttle keys apply, read back, refuse a non-number and accept the
    /// zero that spells "off"; unsetting them leaves no empty block behind.
    #[test]
    fn the_login_keys_apply_and_unset_without_leaving_an_empty_block() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(
            login_free_attempts_effective(&cfg),
            ("3".to_string(), true),
            "an absent key reads as the default"
        );
        assert_eq!(login_max_delay_effective(&cfg), ("8".to_string(), true));

        apply(&mut cfg, "auth.login.free_attempts", "0").unwrap();
        apply(&mut cfg, "auth.login.max_delay", "0").unwrap();
        assert_eq!(cfg.auth_login_free_attempts(), 0);
        assert!(cfg.auth_login_max_delay().is_zero());
        assert_eq!(login_max_delay_effective(&cfg), ("0".to_string(), false));

        let err = apply(&mut cfg, "auth.login.max_delay", "a while").unwrap_err();
        assert!(err.to_string().contains("whole number of seconds"), "{err}");

        unset(&mut cfg, "auth.login.free_attempts").unwrap();
        unset(&mut cfg, "auth.login.max_delay").unwrap();
        assert!(
            cfg.auth.is_none(),
            "the only set fields were cleared, so both blocks should vanish"
        );
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("login"),
            "an emptied login block must not round-trip into the yaml: {yaml}"
        );
    }

    // --- secrets ------------------------------------------------------------

    /// Every key the registry flags as a secret is invisible on every display
    /// path, and the flag is the only thing that makes it so: a value is
    /// applied, then looked for in the snapshot and in the overlay's doctor
    /// listing and `Debug`. Registry-driven, so the next credential-shaped
    /// key is covered by setting its flag and nothing else.
    #[test]
    fn every_secret_key_is_masked_on_every_display_path() {
        let secrets: Vec<&SettingSpec> = registry().iter().filter(|s| s.secret).collect();
        assert_eq!(
            secrets.iter().map(|s| s.key).collect::<Vec<_>>(),
            vec![
                "database.url",
                "auth.oidc.client_secret",
                "automation.webhook.secret"
            ],
        );

        for spec in secrets {
            assert!(is_secret_key(spec.key), "{}", spec.key);
            let marker = format!("marker-{}", spec.key.replace('.', "-"));

            // Unset: empty and a default, so `(set)` really means set.
            let unset = snapshot(&GlobalConfig::default(), &EnvOverlay::default())
                .into_iter()
                .find(|v| v.key == spec.key)
                .unwrap();
            assert_eq!(unset.value, "", "{}", spec.key);
            assert_eq!(unset.source, SettingSource::Default, "{}", spec.key);

            // Set in the file: masked, stored, and the marker is nowhere.
            let mut config = GlobalConfig::default();
            apply(&mut config, spec.key, &marker).unwrap();
            let views = snapshot(&config, &EnvOverlay::default());
            let view = views.iter().find(|v| v.key == spec.key).unwrap();
            assert_eq!(view.value, SECRET_DISPLAY, "{}", spec.key);
            assert_eq!(view.source, SettingSource::Config, "{}", spec.key);
            assert!(
                !views.iter().any(|v| v.value.contains(&marker)),
                "{} leaked into the snapshot",
                spec.key
            );
            assert_eq!(spec.display(&config).0, SECRET_DISPLAY);

            // Set by the environment: masked in the snapshot, in doctor's
            // override listing and in the overlay's own render.
            let overlay = EnvOverlay::from_vars([(spec.env_var(), marker.clone())]).unwrap();
            let view = snapshot(&GlobalConfig::default(), &overlay)
                .into_iter()
                .find(|v| v.key == spec.key)
                .unwrap();
            assert_eq!(view.value, SECRET_DISPLAY, "{}", spec.key);
            assert_eq!(view.source, SettingSource::Env, "{}", spec.key);
            let (_, _, shown) = overlay
                .active_overrides()
                .into_iter()
                .find(|(_, key, _)| key == spec.key)
                .unwrap();
            assert_eq!(shown, SECRET_DISPLAY, "{}", spec.key);
            let rendered = format!("{overlay:?}");
            assert!(!rendered.contains(&marker), "{rendered}");
        }
    }

    /// A key that is not flagged shows its value, so the flag is not
    /// accidentally masking everything.
    #[test]
    fn a_plain_key_is_not_a_secret_and_shows_its_value() {
        assert!(!is_secret_key("auth.oidc.client_id"));
        assert!(!is_secret_key("no.such.key"));
        let mut config = GlobalConfig::default();
        apply(&mut config, "auth.oidc.client_id", "app-1234").unwrap();
        let view = snapshot(&config, &EnvOverlay::default())
            .into_iter()
            .find(|v| v.key == "auth.oidc.client_id")
            .unwrap();
        assert_eq!(view.value, "app-1234");
    }

    // --- auth.oidc.* --------------------------------------------------------

    /// One key of the oidc block for the round-trip table: its setting key, a
    /// representative value and the field that value must land in.
    type OidcCase = (
        &'static str,
        &'static str,
        fn(&OidcConfig) -> Option<&String>,
    );

    /// Every key in the block round-trips through its own accessor and leaves
    /// no residue behind: unsetting the one key that was set drops the oidc
    /// block and the auth block that only existed to hold it.
    #[test]
    fn every_oidc_key_round_trips_and_unsets_back_to_nothing() {
        let cases: [OidcCase; 6] = [
            ("auth.oidc.issuer", "https://login.example.com/v2.0", |o| {
                o.issuer.as_ref()
            }),
            ("auth.oidc.client_id", "app-1234", |o| o.client_id.as_ref()),
            ("auth.oidc.client_secret", "hunter2", |o| {
                o.client_secret.as_ref()
            }),
            ("auth.oidc.name", "Example SSO", |o| o.name.as_ref()),
            ("auth.oidc.scopes", "openid profile email", |o| {
                o.scopes.as_ref()
            }),
            ("auth.oidc.default_role", "editor", |o| {
                o.default_role.as_ref()
            }),
        ];

        for (key, value, field) in cases {
            let mut cfg = GlobalConfig::default();
            apply(&mut cfg, key, value).unwrap();
            assert_eq!(
                cfg.auth_oidc().and_then(field).map(String::as_str),
                Some(value),
                "{key} should round-trip"
            );

            unset(&mut cfg, key).unwrap();
            assert!(
                cfg.auth.is_none(),
                "{key} was the only set field, so both blocks should vanish"
            );
            let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
            assert!(
                !yaml.contains("oidc"),
                "an emptied oidc block must not round-trip into the yaml: {yaml}"
            );
        }
    }

    /// Unsetting one key of several leaves the rest of the block standing:
    /// the collapse is about an emptied block, not about any unset.
    #[test]
    fn unsetting_one_oidc_key_keeps_the_rest_of_the_block() {
        let mut cfg = GlobalConfig::default();
        apply(
            &mut cfg,
            "auth.oidc.issuer",
            "https://login.example.com/v2.0",
        )
        .unwrap();
        apply(&mut cfg, "auth.oidc.client_id", "app-1234").unwrap();

        unset(&mut cfg, "auth.oidc.client_id").unwrap();
        assert_eq!(
            cfg.auth_oidc().and_then(|o| o.issuer.as_deref()),
            Some("https://login.example.com/v2.0")
        );
    }

    /// An absent block is SSO off, and that is what the accessor says.
    #[test]
    fn auth_oidc_is_absent_until_a_key_is_set() {
        let mut cfg = GlobalConfig::default();
        assert!(cfg.auth_oidc().is_none());
        apply(&mut cfg, "auth.mcp", "true").unwrap();
        assert!(
            cfg.auth_oidc().is_none(),
            "an auth block without oidc is still SSO off"
        );
    }

    /// `common`, `organizations` and `consumers` are the tenant-independent
    /// Entra endpoints. They discover fine and then fail as an issuer mismatch
    /// on the first token, so they are refused here with the same correction
    /// the template gets.
    #[test]
    fn oidc_issuer_refuses_the_tenant_independent_entra_endpoints() {
        for endpoint in ["common", "organizations", "consumers"] {
            let mut config = GlobalConfig::default();
            let err = apply(
                &mut config,
                "auth.oidc.issuer",
                &format!("https://login.microsoftonline.com/{endpoint}/v2.0"),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("tenant-specific"),
                "{endpoint}: {err}"
            );
            assert!(config.auth.is_none(), "{endpoint} must not be written");
            // Case and a trailing slash do not get it past the guard.
            let err = apply(
                &mut config,
                "auth.oidc.issuer",
                &format!(
                    "https://LOGIN.microsoftonline.com/{}/v2.0/",
                    endpoint.to_uppercase()
                ),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("tenant-specific"),
                "{endpoint}: {err}"
            );
        }
        // A tenant whose id merely starts with one of those words is a tenant.
        let mut config = GlobalConfig::default();
        apply(
            &mut config,
            "auth.oidc.issuer",
            "https://login.microsoftonline.com/commonwealth-corp/v2.0",
        )
        .unwrap();
    }

    #[test]
    fn oidc_issuer_refuses_the_entra_template() {
        let mut config = GlobalConfig::default();
        let err = apply(
            &mut config,
            "auth.oidc.issuer",
            "https://login.microsoftonline.com/{tenantid}/v2.0",
        )
        .unwrap_err();
        assert!(err.to_string().contains("tenant-specific"), "{err}");
        assert!(
            config.auth.is_none(),
            "a rejected issuer must not be written"
        );

        // The casing a portal page actually shows is refused too.
        let err = apply(
            &mut config,
            "auth.oidc.issuer",
            "https://login.microsoftonline.com/{tenantId}/v2.0",
        )
        .unwrap_err();
        assert!(err.to_string().contains("tenant-specific"), "{err}");

        // The tenant-specific url the message points at is accepted.
        apply(
            &mut config,
            "auth.oidc.issuer",
            "https://login.microsoftonline.com/9f1c-tenant/v2.0",
        )
        .unwrap();
    }

    #[test]
    fn the_webhook_secret_is_shown_as_set() {
        let mut config = GlobalConfig::default();
        apply(&mut config, "automation.webhook.secret", "hunter2").unwrap();
        let view = snapshot(&config, &EnvOverlay::default())
            .into_iter()
            .find(|v| v.key == "automation.webhook.secret")
            .unwrap();
        assert_eq!(view.value, SECRET_DISPLAY);
        assert_eq!(view.source, SettingSource::Config);
        assert!(is_secret_key("automation.webhook.secret"));
        assert!(!format!("{config:?}").contains("hunter2"));
        assert_eq!(
            config
                .automation
                .as_ref()
                .and_then(|a| a.webhook.as_ref())
                .and_then(|w| w.secret.as_deref()),
            Some("hunter2")
        );
        unset(&mut config, "automation.webhook.secret").unwrap();
        assert!(config.automation.is_none(), "an emptied block is dropped");
    }

    #[test]
    fn the_webhook_url_and_the_threshold_validate_and_default() {
        let mut config = GlobalConfig::default();
        assert!(apply(&mut config, "automation.webhook.url", "ftp://x").is_err());
        assert!(
            apply(
                &mut config,
                "automation.webhook.url",
                "https://hooks.example.com/a"
            )
            .is_ok()
        );
        assert!(apply(&mut config, "automation.evolve_threshold", "many").is_err());
        assert!(apply(&mut config, "automation.evolve_threshold", "0").is_err());
        let default = snapshot(&GlobalConfig::default(), &EnvOverlay::default())
            .into_iter()
            .find(|v| v.key == "automation.evolve_threshold")
            .unwrap();
        assert_eq!(default.value, "20");
        assert_eq!(default.source, SettingSource::Default);
        apply(&mut config, "automation.evolve_threshold", "5").unwrap();
        assert_eq!(config.automation_evolve_threshold(), 5);
        unset(&mut config, "automation.evolve_threshold").unwrap();
        assert_eq!(config.automation_evolve_threshold(), 20);
    }

    #[test]
    fn oidc_client_secret_never_echoes() {
        let mut config = GlobalConfig::default();
        apply(&mut config, "auth.oidc.client_secret", "hunter2").unwrap();

        let view = snapshot(&config, &EnvOverlay::default())
            .into_iter()
            .find(|v| v.key == "auth.oidc.client_secret")
            .unwrap();
        assert!(!view.value.contains("hunter2"), "{}", view.value);
        assert_eq!(view.value, SECRET_DISPLAY);
        assert_eq!(view.source, SettingSource::Config);
        // The secret is still stored: only the display is redacted.
        assert_eq!(
            config.auth_oidc().and_then(|o| o.client_secret.as_deref()),
            Some("hunter2")
        );
    }

    /// An unset secret shows nothing at all, so `(set)` really does mean set.
    #[test]
    fn oidc_client_secret_shows_empty_when_unset() {
        let config = GlobalConfig::default();
        let view = snapshot(&config, &EnvOverlay::default())
            .into_iter()
            .find(|v| v.key == "auth.oidc.client_secret")
            .unwrap();
        assert_eq!(view.value, "");
        assert_eq!(view.source, SettingSource::Default);
    }

    /// A secret supplied by the environment is redacted on the same terms as
    /// one in the file, and the source still says where it came from.
    #[test]
    fn an_env_supplied_oidc_secret_is_redacted_too() {
        let overlay = EnvOverlay::from_vars([(
            "CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET".to_string(),
            "env-hunter2".to_string(),
        )])
        .unwrap();
        let view = snapshot(&GlobalConfig::default(), &overlay)
            .into_iter()
            .find(|v| v.key == "auth.oidc.client_secret")
            .unwrap();
        assert_eq!(view.value, SECRET_DISPLAY);
        assert_eq!(view.source, SettingSource::Env);
    }

    #[test]
    fn oidc_default_role_accepts_the_three_roles_and_canonicalizes_casing() {
        let mut cfg = GlobalConfig::default();
        for (typed, stored) in [
            ("viewer", "viewer"),
            ("Editor", "editor"),
            ("ADMIN", "admin"),
        ] {
            apply(&mut cfg, "auth.oidc.default_role", typed).unwrap();
            assert_eq!(
                cfg.auth_oidc().and_then(|o| o.default_role.as_deref()),
                Some(stored)
            );
        }
    }

    // --- auth.oidc.redirect_uri -----------------------------------------------

    #[test]
    fn oidc_redirect_uri_round_trips_and_unsets_back_to_nothing() {
        let mut cfg = GlobalConfig::default();
        let configured = "https://kb.example.test/api/v1/auth/oidc/callback";
        apply(&mut cfg, "auth.oidc.redirect_uri", configured).unwrap();
        assert_eq!(
            cfg.auth_oidc().and_then(|o| o.redirect_uri.as_deref()),
            Some(configured)
        );
        assert_eq!(
            oidc_redirect_uri_effective(&cfg),
            (configured.to_string(), false)
        );
        unset(&mut cfg, "auth.oidc.redirect_uri").unwrap();
        assert!(cfg.auth.is_none(), "the emptied blocks go with it");
        assert_eq!(oidc_redirect_uri_effective(&cfg), (String::new(), true));
    }

    /// The address the provider sends the browser back to has to be one this
    /// instance actually serves the callback at, and one an identity may
    /// safely cross: https everywhere except a loopback development server.
    #[test]
    fn oidc_redirect_uri_is_validated_where_it_is_set() {
        for good in [
            "https://kb.example.test/api/v1/auth/oidc/callback",
            "https://kb.example.test:8443/api/v1/auth/oidc/callback",
            "http://localhost:8787/api/v1/auth/oidc/callback",
            "http://127.0.0.1:8787/api/v1/auth/oidc/callback",
        ] {
            let mut cfg = GlobalConfig::default();
            apply(&mut cfg, "auth.oidc.redirect_uri", good).unwrap_or_else(|e| {
                panic!("{good} should be accepted: {e}");
            });
            assert!(oidc_redirect_uri_problem(good).is_none());
        }

        let cases = [
            ("http://kb.example.test/api/v1/auth/oidc/callback", "https"),
            (
                "https://kb.example.test/callback",
                "/api/v1/auth/oidc/callback",
            ),
            ("/api/v1/auth/oidc/callback", "absolute"),
            ("not a url at all", "absolute"),
            // A url parser reads it as '/', which would hide a prefix or a
            // dot segment from the checks below it.
            (
                "https://kb.example.test\\kb/api/v1/auth/oidc/callback",
                "backslash",
            ),
            (
                "https://kb.example.test/kb\\..\\x/api/v1/auth/oidc/callback",
                "backslash",
            ),
            (
                "https://kb.example.test\\api\\v1\\auth\\oidc\\callback",
                "backslash",
            ),
        ];
        for (bad, phrase) in cases {
            let mut cfg = GlobalConfig::default();
            let err = apply(&mut cfg, "auth.oidc.redirect_uri", bad)
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(phrase),
                "{bad} must be refused with teaching text naming '{phrase}', got: {err}"
            );
            assert!(cfg.auth.is_none(), "a rejected value is not written");
        }
    }

    #[test]
    fn oidc_redirect_uri_may_carry_a_prefix_in_front_of_the_callback() {
        for good in [
            "https://kb.example.test/crystalline/api/v1/auth/oidc/callback",
            "https://kb.example.test/team/kb/api/v1/auth/oidc/callback",
        ] {
            assert!(oidc_redirect_uri_problem(good).is_none(), "{good}");
        }
        for (bad, phrase) in [
            (
                "https://kb.example.test/Crystalline/api/v1/auth/oidc/callback",
                "lower-case",
            ),
            (
                "https://kb.example.test/api/api/v1/auth/oidc/callback",
                "cannot start with 'api'",
            ),
            (
                "https://kb.example.test/crystalline/api/v1/auth/oidc/callback/x",
                OIDC_CALLBACK_PATH,
            ),
            (
                "https://kb.example.test/a/../api/v1/auth/oidc/callback",
                "'..' segment",
            ),
            (
                "https://kb.example.test/A/../api/v1/auth/oidc/callback",
                "'..' segment",
            ),
        ] {
            let problem = oidc_redirect_uri_problem(bad).unwrap();
            assert!(problem.contains(phrase), "{bad}: {problem}");
        }
    }

    #[test]
    fn a_redirect_uri_under_another_path_than_public_url_is_refused_naming_both() {
        let overlay = EnvOverlay::default();
        let mut file = GlobalConfig::default();
        apply_checked(
            &mut file,
            &overlay,
            "service.public_url",
            "https://kb.example/crystalline",
        )
        .unwrap();
        apply_checked(
            &mut file,
            &overlay,
            "auth.oidc.redirect_uri",
            "https://kb.example/crystalline/api/v1/auth/oidc/callback",
        )
        .unwrap();

        let err = apply_checked(
            &mut file,
            &overlay,
            "auth.oidc.redirect_uri",
            "https://kb.example/api/v1/auth/oidc/callback",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("https://kb.example/api/v1/auth/oidc/callback")
                && err.contains("https://kb.example/crystalline"),
            "the refusal names both values: {err}"
        );
        assert_eq!(
            file.auth_oidc().and_then(|o| o.redirect_uri.as_deref()),
            Some("https://kb.example/crystalline/api/v1/auth/oidc/callback"),
            "a refused write changes nothing"
        );

        let err = apply_checked(
            &mut file,
            &overlay,
            "service.public_url",
            "https://kb.example/other",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("/other") && err.contains("/crystalline/api/v1"),
            "{err}"
        );
        assert_eq!(
            file.service_public_url(),
            Some("https://kb.example/crystalline")
        );
    }

    #[test]
    fn without_public_url_the_redirect_uri_may_carry_no_prefix() {
        let mut cfg = GlobalConfig::default();
        apply(
            &mut cfg,
            "auth.oidc.redirect_uri",
            "https://kb.example/crystalline/api/v1/auth/oidc/callback",
        )
        .unwrap();
        let problem = oidc_pair_problem(&cfg).unwrap();
        assert!(
            problem.contains("service.public_url is not set"),
            "{problem}"
        );
        let mut root = GlobalConfig::default();
        apply(
            &mut root,
            "auth.oidc.redirect_uri",
            "https://kb.example/api/v1/auth/oidc/callback",
        )
        .unwrap();
        assert_eq!(
            oidc_pair_problem(&root),
            None,
            "0.23.0's shape is still fine"
        );
    }

    /// The unset arm of the pair rule on a set: a prefixed redirect uri is
    /// refused while `service.public_url` is not set, naming both.
    #[test]
    fn a_prefixed_redirect_uri_is_refused_while_public_url_is_unset() {
        let overlay = EnvOverlay::default();
        let mut file = GlobalConfig::default();
        let err = apply_checked(
            &mut file,
            &overlay,
            "auth.oidc.redirect_uri",
            "https://kb.example/crystalline/api/v1/auth/oidc/callback",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("https://kb.example/crystalline/api/v1/auth/oidc/callback")
                && err.contains("service.public_url is not set"),
            "{err}"
        );
        assert!(
            file.auth_oidc().is_none(),
            "a refused write changes nothing"
        );
    }

    /// The unset arm of the pair rule on an unset: taking `service.public_url`
    /// away from under a prefixed redirect uri is refused, and taking the
    /// redirect uri away is always fine.
    #[test]
    fn unsetting_public_url_under_a_prefixed_redirect_uri_is_refused() {
        let overlay = EnvOverlay::default();
        let mut file = GlobalConfig::default();
        apply_checked(
            &mut file,
            &overlay,
            "service.public_url",
            "https://kb.example/crystalline",
        )
        .unwrap();
        apply_checked(
            &mut file,
            &overlay,
            "auth.oidc.redirect_uri",
            "https://kb.example/crystalline/api/v1/auth/oidc/callback",
        )
        .unwrap();

        let err = unset_checked(&mut file, &overlay, "service.public_url")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("https://kb.example/crystalline/api/v1/auth/oidc/callback")
                && err.contains("service.public_url is not set"),
            "{err}"
        );
        assert_eq!(
            file.service_public_url(),
            Some("https://kb.example/crystalline"),
            "a refused unset changes nothing"
        );

        unset_checked(&mut file, &overlay, "auth.oidc.redirect_uri").unwrap();
        unset_checked(&mut file, &overlay, "service.public_url").unwrap();
        assert_eq!(file.service_public_url(), None);
    }

    #[test]
    fn the_environment_applies_the_pair_in_any_order() {
        // The overlay uses plain `apply`, so two variables never refuse each
        // other by the order they arrive in; the pair is checked at startup.
        let public = (
            "CRYSTALLINE_SERVICE_PUBLIC_URL".to_string(),
            "https://kb.example/crystalline".to_string(),
        );
        let redirect = (
            "CRYSTALLINE_AUTH_OIDC_REDIRECT_URI".to_string(),
            "https://kb.example/crystalline/api/v1/auth/oidc/callback".to_string(),
        );
        for vars in [
            vec![public.clone(), redirect.clone()],
            vec![redirect.clone(), public.clone()],
        ] {
            let overlay = EnvOverlay::from_vars(vars).unwrap();
            let effective = overlay.apply(&GlobalConfig::default());
            assert_eq!(
                effective.service_public_url(),
                Some("https://kb.example/crystalline")
            );
            assert_eq!(
                effective
                    .auth_oidc()
                    .and_then(|o| o.redirect_uri.as_deref()),
                Some("https://kb.example/crystalline/api/v1/auth/oidc/callback")
            );
            assert_eq!(oidc_pair_problem(&effective), None);
        }
    }

    #[test]
    fn oidc_redirect_uri_names_the_setting_in_every_refusal() {
        for bad in ["http://kb.example.test/api/v1/auth/oidc/callback", "junk"] {
            let problem = oidc_redirect_uri_problem(bad).unwrap();
            assert!(
                problem.contains("auth.oidc.redirect_uri"),
                "the refusal must name the key it is about: {problem}"
            );
        }
    }

    #[test]
    fn oidc_default_role_refuses_an_unknown_role() {
        let mut cfg = GlobalConfig::default();
        let err = apply(&mut cfg, "auth.oidc.default_role", "owner").unwrap_err();
        assert!(
            err.to_string().contains("none, viewer, editor or admin"),
            "{err}"
        );
        assert!(cfg.auth.is_none(), "a rejected role must not be written");
    }

    /// Unset is how a key is turned off; an empty string would leave a
    /// present-but-blank value behind, so it is refused with that instruction.
    #[test]
    fn an_empty_oidc_value_is_refused_with_the_unset_instruction() {
        let mut cfg = GlobalConfig::default();
        for key in [
            "auth.oidc.issuer",
            "auth.oidc.client_id",
            "auth.oidc.client_secret",
            "auth.oidc.name",
            "auth.oidc.scopes",
            "auth.oidc.default_role",
        ] {
            let err = apply(&mut cfg, key, "   ").unwrap_err();
            assert!(err.to_string().contains("unset it instead"), "{key}: {err}");
        }
        assert!(cfg.auth.is_none());
    }

    #[test]
    fn oidc_scopes_normalize_to_one_space_separated_parameter() {
        let mut cfg = GlobalConfig::default();
        apply(&mut cfg, "auth.oidc.scopes", "  openid   profile\n email ").unwrap();
        assert_eq!(
            cfg.auth_oidc().and_then(|o| o.scopes.as_deref()),
            Some("openid profile email")
        );
    }

    /// Every oidc key is startup-effective: the relying party is built once
    /// when the HTTP surface comes up, so a change waits for the next start.
    #[test]
    fn every_oidc_key_is_startup_effective() {
        for spec in registry()
            .iter()
            .filter(|s| s.key.starts_with("auth.oidc."))
        {
            assert!(spec.startup_effective, "{}", spec.key);
        }
    }

    #[test]
    fn the_remote_deadline_is_milliseconds_between_a_tenth_and_sixty_seconds() {
        let mut cfg = GlobalConfig::default();
        assert_eq!(cfg.remote_deadline_ms(), 3000, "three seconds unless set");
        apply(&mut cfg, "remote.deadline_ms", "1500").unwrap();
        assert_eq!(cfg.remote_deadline_ms(), 1500);
        for bad in ["99", "60001", "soon", "-1"] {
            let err = apply(&mut cfg, "remote.deadline_ms", bad).unwrap_err();
            assert!(
                err.to_string()
                    .contains("remote.deadline_ms must be between 100 and 60000"),
                "{bad}: {err}"
            );
        }
        unset(&mut cfg, "remote.deadline_ms").unwrap();
        assert!(
            cfg.remote.is_none(),
            "an unset key leaves no empty block behind"
        );
    }

    #[test]
    fn the_remote_deadline_applies_without_a_restart() {
        let spec = registry()
            .iter()
            .find(|s| s.key == "remote.deadline_ms")
            .unwrap();
        assert!(!spec.startup_effective, "the next fan-out reads it");
        assert_eq!(spec.kind, SettingKind::U64);
    }
}

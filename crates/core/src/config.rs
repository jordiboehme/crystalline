//! Configuration types and IO.
//!
//! All Crystalline configuration is YAML, parsed with the same stack as engram
//! frontmatter. This module holds the global `config.yaml`, the per-domain and
//! repo-local `.crystalline.yaml` models, tilde expansion, atomic saves and the
//! XDG-aware default paths. It computes paths only; there is no daemon logic
//! here.

pub mod provision;
pub mod registration;
pub mod root_folder;
pub mod root_pin;
#[cfg(any(test, feature = "testing"))]
mod test_guard;
pub mod write_fence;

pub use provision::Provision;
pub use write_fence::{WriteFence, check_write, fence, refuse_appdata_writes};

use std::path::{Path, PathBuf};

use etcetera::BaseStrategy;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// An error loading, parsing or saving configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// An IO error.
    #[error("config io error at {path}: {source}")]
    Io {
        /// The path involved.
        path: String,
        /// The underlying IO error.
        source: std::io::Error,
    },
    /// A YAML (de)serialization error.
    #[error("config yaml error: {0}")]
    Yaml(String),
    /// The home directory could not be resolved.
    #[error("could not resolve the home directory: {0}")]
    Home(String),
    /// The database configuration is invalid, for example a Postgres backend
    /// without a `postgres://` url. Surfaced at store-factory time, never at
    /// parse time.
    #[error("invalid database configuration: {0}")]
    Database(String),
    /// A write this process may not make: it runs inside an app package,
    /// where a new file under AppData lands in the package's private copy
    /// (see [`write_fence`]).
    #[error("refused to write {path}: {reason}")]
    PackagedWrite {
        /// The path the write was for.
        path: String,
        /// Why, and what to do instead.
        reason: String,
    },
}

// --- global config -----------------------------------------------------------

/// Where a new file domain lands when no `domains_root` is set: a hidden
/// folder in the home (`%USERPROFILE%\\.crystalline` on Windows), outside the
/// user folders macOS privacy protection guards.
pub const DEFAULT_DOMAINS_ROOT: &str = "~/.crystalline";

/// The default before 0.37.0. Written into `domains_root` once for an
/// install whose domains live there ([`root_pin`]), as this literal text, so
/// it resolves the same on every machine the file is copied to.
pub const LEGACY_DOMAINS_ROOT: &str = "~/Documents/Crystalline";

/// The global `config.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GlobalConfig {
    /// Registered domains, name to entry, in order.
    #[serde(default)]
    pub domains: IndexMap<String, DomainEntry>,
    /// The default root folder new file domains are created under, when the
    /// caller does not give an explicit path: a domain named `foo` lands at
    /// `<domains_root>/foo`. Absent means [`DEFAULT_DOMAINS_ROOT`], the
    /// hidden `~/.crystalline`. An install from before 0.37.0 whose domains
    /// live under [`LEGACY_DOMAINS_ROOT`] gets that value written here once
    /// ([`root_pin`]), so its new domains keep landing beside the old ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domains_root: Option<PathBuf>,
    /// Service settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceConfig>,
    /// Embedding provider settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embeddings: Option<EmbeddingsConfig>,
    /// Prompt routing settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<PromptConfig>,
    /// Storage backend settings. Absent means the Turso backend at the default
    /// `index.db` path, so every existing config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<DatabaseConfig>,
    /// GitHub collaboration settings. Absent means the feature is off: no
    /// collaboration tools are shown and the origin poller never runs, so
    /// every existing config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<GitHubConfig>,
    /// Search ranking settings. Absent means the built-in defaults, so every
    /// existing config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchConfig>,
    /// Skill-serving settings. Absent means the shipped agent skills are
    /// served over MCP to every client except a local harness this machine
    /// already onboarded, the [`SkillsServe::Auto`] default, so every existing
    /// config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<SkillsConfig>,
    /// Generated index-file settings. Absent means every file domain keeps an
    /// `index.md` per folder, the default, so every existing config keeps
    /// working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<IndexConfig>,
    /// Capture-time advisory settings. Absent means the advisory is on, so
    /// every existing config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<CaptureConfig>,
    /// Background maintenance settings the sweep reads. Absent means the
    /// contradiction check is off, so every existing config keeps working
    /// untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evolve: Option<EvolveConfig>,
    /// Per-prompt recall settings. Absent means the hook is on with its
    /// defaults, so every existing config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall: Option<RecallConfig>,
    /// Settings for the servers this machine offers domains from
    /// (`crystalline connect`). Absent means the defaults, so every existing
    /// config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteConfig>,
    /// Write-provenance settings. Absent means the actor recorded on a write
    /// is derived from the connected client, so every existing config keeps
    /// working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<IdentityConfig>,
    /// Authentication settings for the served API. Absent means no trusted
    /// header is honoured and anonymous access stays off, so every existing
    /// config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthConfig>,
    /// Settings for the headless reflect and evolve loops: where the signed
    /// webhook goes and when maintenance work counts as waiting. Absent means
    /// no webhook is configured and the default threshold, so every existing
    /// config keeps working untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<AutomationConfig>,
    /// The opt-in update check. Absent means the check is off and a release
    /// waits the default age, so every existing config keeps working
    /// untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateConfig>,
    /// What a Reflection page may draw on from other domains. Absent means
    /// [`CiteShared::On`] and [`BackupSources::Full`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflection: Option<ReflectionConfig>,
}

impl GlobalConfig {
    /// Whether `embeddings.acceleration` is `off`.
    pub fn acceleration_off(&self) -> bool {
        self.embeddings
            .as_ref()
            .is_some_and(|e| e.acceleration == Some(Acceleration::Off))
    }

    /// Whether the served content API is read-only, from `service.read_only`.
    /// Absent config or an absent key means read-write (false). This is the
    /// config layer of the effective mode; an explicit `--read-only` flag on
    /// `serve` or `mcp` can force it true on top of this, never false.
    pub fn read_only(&self) -> bool {
        self.service
            .as_ref()
            .and_then(|s| s.read_only)
            .unwrap_or(false)
    }

    /// Whether the HTTP endpoint serves the JSON API under `/api/v1`, from
    /// `service.api`. Absent config or an absent key means on (true): a daemon
    /// with the HTTP transport enabled serves the API. False leaves the MCP
    /// endpoint and `/health` only. Read once when the HTTP surface starts.
    pub fn api_enabled(&self) -> bool {
        self.service.as_ref().and_then(|s| s.api).unwrap_or(true)
    }

    /// Whether the HTTP endpoint serves the embedded web UI, from
    /// `service.ui`. Absent config or an absent key means on (true), and
    /// `service.api = false` turns the UI off with it: a UI without its API is
    /// a dead shell that can only render a login error. Read once when the HTTP
    /// surface starts.
    pub fn ui_enabled(&self) -> bool {
        self.api_enabled() && self.service.as_ref().and_then(|s| s.ui).unwrap_or(true)
    }

    /// The address people open the Fluid web UI at, from
    /// `service.public_url`, trimmed. `None` when the key is unset or holds
    /// nothing but blanks, which means the address is derived per caller
    /// instead.
    pub fn service_public_url(&self) -> Option<&str> {
        self.service
            .as_ref()
            .and_then(|s| s.public_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The name this instance shows people on a shared database: the host
    /// of `service.public_url` (with its port when that is not the scheme's
    /// own) when it is set, else this machine's hostname
    /// (without a trailing `.local`). `None` when neither is known; the
    /// instance id stands in then. Two instances under one name get a short
    /// id added where the name is recorded.
    pub fn instance_name(&self) -> Option<String> {
        let from_url = self
            .service_public_url()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| {
                let host = u.host_str()?;
                // A port that is not the scheme's own tells two instances
                // on one machine apart.
                Some(match u.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host.to_string(),
                })
            });
        from_url
            .or_else(|| whoami::hostname().ok())
            .map(|name| {
                let name = name.trim();
                name.strip_suffix(".local").unwrap_or(name).to_string()
            })
            .filter(|name| !name.is_empty())
    }

    /// How the MCP server encodes list-shaped tool results, from
    /// `service.response_format`. Absent config or an absent key means TOON,
    /// the token-efficient default; `json` restores plain compact JSON for
    /// every tool.
    pub fn response_format(&self) -> ResponseFormat {
        self.service
            .as_ref()
            .and_then(|s| s.response_format)
            .unwrap_or_default()
    }

    /// The effective database configuration: the configured `database` block,
    /// or the Turso default when absent. The store factory validates this
    /// before opening a backend.
    pub fn database(&self) -> DatabaseConfig {
        self.database.clone().unwrap_or_default()
    }

    /// The root folder new file domains are created under, from `domains_root`
    /// (tilde-expanded), or [`DEFAULT_DOMAINS_ROOT`] (`~/.crystalline`) when
    /// unset. A domain created without an explicit path lands at
    /// `<domains_root>/<name>`. A plain resolver: it never looks at the
    /// registered domains.
    pub fn domains_root(&self) -> PathBuf {
        match &self.domains_root {
            Some(p) => expand_tilde(&p.to_string_lossy()),
            None => expand_tilde(DEFAULT_DOMAINS_ROOT),
        }
    }

    /// Whether GitHub collaboration is turned on, from `github.enabled`.
    /// Absent config or an absent key means off (false), so an unconfigured
    /// install shows no collaboration tools and runs no origin poller.
    pub fn github_enabled(&self) -> bool {
        self.github
            .as_ref()
            .and_then(|g| g.enabled)
            .unwrap_or(false)
    }

    /// Whether shares may stack their proposals, from `github.stacks`. Absent
    /// config or an absent key means yes (true): where the forge serves the
    /// stacked pull request endpoints a share adds a layer, and setting the
    /// key to `false` forces the single living proposal behavior everywhere.
    pub fn github_stacks(&self) -> bool {
        self.github.as_ref().and_then(|g| g.stacks).unwrap_or(true)
    }

    /// What `github.share_identity` says, and nothing more: `None` when the
    /// key is absent, the raw half of the answer. Whose identity a share runs
    /// under also depends on whether a GitHub App is configured, which a config
    /// cannot know, so a reader asks [`EffectiveShareIdentity::resolve`] (in the
    /// engine, `Engine::share_identity_effective`).
    ///
    /// Only the exact word `personal` selects [`ShareIdentityMode::Personal`].
    /// Any other stored value, an empty one too, reads as
    /// [`ShareIdentityMode::Instance`], and that tolerance is deliberate: a
    /// config file is hand-editable, so a typo (or a spelling a newer build
    /// writes) must not silently move an instance into or out of the stricter
    /// mode, nor hand the choice back to the default. The settings registry is
    /// the asymmetric half of this pair - it refuses anything but the two words
    /// on the way in, so a value Crystalline itself wrote always reads back as
    /// what was set.
    pub fn github_share_identity_setting(&self) -> Option<ShareIdentityMode> {
        let value = self.github.as_ref()?.share_identity.as_deref()?;
        Some(match value.trim() {
            "personal" => ShareIdentityMode::Personal,
            _ => ShareIdentityMode::Instance,
        })
    }

    /// The Crystalline account whose connected GitHub identity an agent share
    /// over HTTP MCP runs under in personal mode, from
    /// `github.agent_identity`. Absent or empty means None: that transport has
    /// no acting user of its own, so without a configured account its write
    /// verbs are refused rather than falling back to the instance token.
    /// With a GitHub App it is also the account the MCP open tier acts as on
    /// a domain GitHub governs, never with more than the editor role.
    pub fn github_agent_identity(&self) -> Option<&str> {
        self.github
            .as_ref()
            .and_then(|g| g.agent_identity.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The configured salience-prior weight, or `None` to use the store default.
    pub fn salience_weight(&self) -> Option<f64> {
        self.search.as_ref().and_then(|s| s.salience_weight)
    }

    /// The configured retired-status ranking multiplier, or `None` to use the
    /// store default.
    pub fn retired_weight(&self) -> Option<f64> {
        self.search.as_ref().and_then(|s| s.retired_weight)
    }

    /// How the shipped agent skills are served over MCP, from `skills.serve`.
    /// Absent config or an absent key means [`SkillsServe::Auto`]: a locally
    /// installed harness that already carries the skills as files is served
    /// the lean surface, everyone else the full one. See [`SkillsServe`].
    pub fn skills_serve(&self) -> SkillsServe {
        self.skills
            .as_ref()
            .and_then(|s| s.serve)
            .unwrap_or(SkillsServe::Auto)
    }

    /// The override for how a harness's skills are delivered, from
    /// `skills.mcp.<harness-id>`. An absent block or key means `Auto`.
    pub fn skill_delivery_override(
        &self,
        kind: crate::harness::HarnessKind,
    ) -> crate::harness::SkillDeliveryOverride {
        self.skills
            .as_ref()
            .and_then(|s| s.mcp.as_ref())
            .and_then(|m| m.get(kind.id()))
            .copied()
            .unwrap_or_default()
    }

    /// Whether a page of a domain may cite another shared domain whatever
    /// its Reflection-only readers read, from `reflection.cite_shared`.
    /// Absent means [`CiteShared::On`].
    pub fn reflection_cite_shared(&self) -> CiteShared {
        self.reflection
            .as_ref()
            .and_then(|r| r.cite_shared)
            .unwrap_or_default()
    }

    /// How the GitHub half of the source rule applies to a page backed up
    /// to GitHub, from `reflection.backup_sources`. Absent means
    /// [`BackupSources::Full`].
    pub fn reflection_backup_sources(&self) -> BackupSources {
        self.reflection
            .as_ref()
            .and_then(|r| r.backup_sources)
            .unwrap_or_default()
    }

    /// Whether a file domain keeps a generated `index.md` in every folder that
    /// holds knowledge, from `index.files`. Absent config or an absent key
    /// means on (true): the index files let a domain be navigated statically,
    /// without Crystalline running. Virtual domains have no files, so the
    /// setting never applies to them.
    pub fn index_files(&self) -> bool {
        self.index.as_ref().and_then(|i| i.files).unwrap_or(true)
    }

    /// Whether a write or content edit receipt carries the `similar`
    /// advisory, from `capture.similar`. Absent config or an absent key means
    /// on (true): the advisory is the write telling the writer what it
    /// already knew.
    pub fn capture_similar(&self) -> bool {
        self.capture
            .as_ref()
            .and_then(|c| c.similar)
            .unwrap_or(true)
    }

    /// The contradiction check's profile, from `evolve.contradictions`:
    /// `off` or `full`. Absent means
    /// [`DEFAULT_EVOLVE_CONTRADICTIONS`]. Returned as written; the engine maps
    /// it to a model and reads anything it does not know as off.
    pub fn evolve_contradictions(&self) -> &str {
        self.evolve
            .as_ref()
            .and_then(|e| e.contradictions.as_deref())
            .unwrap_or(DEFAULT_EVOLVE_CONTRADICTIONS)
    }

    /// Whether the per-prompt hook speaks at all, from `recall.enabled`.
    /// Absent config or an absent key means on (true).
    pub fn recall_enabled(&self) -> bool {
        self.recall.as_ref().and_then(|r| r.enabled).unwrap_or(true)
    }

    /// How many engrams the per-prompt hook may hand the agent at once, from
    /// `recall.limit`, clamped to 1 to 5. Absent means 3.
    pub fn recall_limit(&self) -> usize {
        self.recall
            .as_ref()
            .and_then(|r| r.limit)
            .unwrap_or(DEFAULT_RECALL_LIMIT)
            .clamp(1, 5) as usize
    }

    /// The hybrid score an engram must reach before the per-prompt hook names
    /// it, from `recall.min_score`. Absent means 0.69.
    pub fn recall_min_score(&self) -> f64 {
        self.recall
            .as_ref()
            .and_then(|r| r.min_score)
            .unwrap_or(DEFAULT_RECALL_MIN_SCORE)
    }

    /// How long a call over all domains waits for each connected server, from
    /// `remote.deadline_ms`, clamped to 100 to 60000. Absent means 3000.
    pub fn remote_deadline_ms(&self) -> u64 {
        self.remote
            .as_ref()
            .and_then(|r| r.deadline_ms)
            .unwrap_or(DEFAULT_REMOTE_DEADLINE_MS)
            .clamp(100, 60_000)
    }

    /// The configured actor recorded as `generated.by` on every write, from
    /// `identity.actor`. Absent means no override: the writer is identified
    /// from the connected client instead.
    pub fn identity_actor(&self) -> Option<&str> {
        self.identity
            .as_ref()
            .and_then(|i| i.actor.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The request header naming the authenticated user, from
    /// `auth.trusted_header`. Absent config or an absent key means the trusted
    /// header is off: no header is believed, whatever a proxy sends.
    pub fn auth_trusted_header(&self) -> Option<&str> {
        self.auth
            .as_ref()
            .and_then(|a| a.trusted_header.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Whether the forward-auth `Remote-*` headers name the signed-in user,
    /// from `auth.proxy_headers`. Absent config or an absent key means off:
    /// a header is believed only where an operator has said a proxy sets it.
    pub fn auth_proxy_headers(&self) -> bool {
        self.auth
            .as_ref()
            .and_then(|a| a.proxy_headers)
            .unwrap_or(false)
    }

    /// Whether a request that carries no identity is served anyway, from
    /// `auth.anonymous`. Absent config or an absent key means off (false).
    pub fn auth_anonymous(&self) -> bool {
        self.auth
            .as_ref()
            .and_then(|a| a.anonymous)
            .unwrap_or(false)
    }

    /// `auth.mcp` as written, `None` when nobody set it. This is not the
    /// answer to "does MCP need sign-in": an unset value depends on the
    /// address the HTTP endpoint binds, so that question goes through
    /// [`McpAuth`], resolved once from the bound address by a daemon
    /// (the engine holds it) or from the configured one by a caller with no
    /// daemon ([`GlobalConfig::auth_mcp_configured`]).
    pub fn auth_mcp_setting(&self) -> Option<bool> {
        self.auth.as_ref().and_then(|a| a.mcp)
    }

    /// `auth.oauth` as written, `None` when nobody set it. Unset follows the
    /// effective `auth.mcp` ([`McpAuth::oauth`]).
    pub fn auth_oauth_setting(&self) -> Option<bool> {
        self.auth.as_ref().and_then(|a| a.oauth)
    }

    /// The address the HTTP endpoint binds by this configuration alone, or
    /// `None` when `service.http` turns it off. Unset and `true` both bind
    /// [`DEFAULT_HTTP_ADDR`], the loopback default. A daemon started with
    /// `--http` binds what the flag says instead; it resolves that itself.
    pub fn configured_http(&self) -> Option<String> {
        match self.service.as_ref().and_then(|s| s.http.as_ref()) {
            Some(HttpSetting::Enabled(false)) => None,
            Some(HttpSetting::Address(a)) => Some(a.clone()),
            Some(HttpSetting::Enabled(true)) | None => Some(DEFAULT_HTTP_ADDR.to_string()),
        }
    }

    /// The effective `auth.mcp` this configuration gives on the address it
    /// configures ([`GlobalConfig::configured_http`]). For a caller with no
    /// running daemon: doctor, status and a CLI command read against the
    /// config. A running daemon's own answer is the engine's
    /// (`Engine::auth_mcp_state`), resolved from the address it bound.
    pub fn auth_mcp_configured(&self) -> McpAuth {
        McpAuth::resolve_published(
            self.auth_mcp_setting(),
            self.configured_http().as_deref(),
            self.service_public_url(),
        )
    }

    /// Whether OAuth would be served on the configured address
    /// ([`McpAuth::oauth`] over [`GlobalConfig::auth_mcp_configured`]).
    pub fn auth_oauth_configured(&self) -> bool {
        self.auth_mcp_configured().oauth(self)
    }

    /// `auth.max_users`. Absent config or an absent key means the default cap.
    pub fn auth_max_users(&self) -> usize {
        self.auth
            .as_ref()
            .and_then(|a| a.max_users)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_MAX_USERS)
    }

    /// The `auth.oidc` block, from `auth.oidc.*`. Absent config or an absent
    /// block means single sign-on is off: SSO is opt-in on top of the local
    /// accounts, never a replacement for them. A present block is not
    /// necessarily a complete one - the relying party decides which fields it
    /// needs and says so - so this hands the block over as configured rather
    /// than pre-judging it.
    pub fn auth_oidc(&self) -> Option<&OidcConfig> {
        self.auth.as_ref().and_then(|a| a.oidc.as_ref())
    }

    /// `auth.login.free_attempts`. Absent config or an absent key means the
    /// default.
    pub fn auth_login_free_attempts(&self) -> u32 {
        self.auth
            .as_ref()
            .and_then(|a| a.login.as_ref())
            .and_then(|l| l.free_attempts)
            .unwrap_or(DEFAULT_LOGIN_FREE_ATTEMPTS)
    }

    /// `automation.evolve_threshold`: how many mechanical maintenance
    /// findings make the evolve trigger send its webhook. Absent means
    /// [`DEFAULT_EVOLVE_THRESHOLD`].
    pub fn automation_evolve_threshold(&self) -> u64 {
        self.automation
            .as_ref()
            .and_then(|a| a.evolve_threshold)
            .unwrap_or(DEFAULT_EVOLVE_THRESHOLD)
    }

    /// `update.check`: whether the daemon looks for a new release once a day.
    /// Absent means off.
    pub fn update_check_enabled(&self) -> bool {
        self.update.as_ref().and_then(|u| u.check).unwrap_or(false)
    }

    /// `update.min_age_hours`: how old a release must be before the check
    /// offers it. Absent means [`DEFAULT_UPDATE_MIN_AGE_HOURS`]; a value a
    /// hand-edited file sets above [`MAX_UPDATE_MIN_AGE_HOURS`] reads as
    /// that bound, as the setter would have refused it.
    pub fn update_min_age_hours(&self) -> u32 {
        self.update
            .as_ref()
            .and_then(|u| u.min_age_hours)
            .unwrap_or(DEFAULT_UPDATE_MIN_AGE_HOURS)
            .min(MAX_UPDATE_MIN_AGE_HOURS)
    }

    /// `auth.invites.managers`: whether the owner or a manager of a private
    /// domain may make invite links to it. Absent means off: only admins
    /// make invite links.
    pub fn auth_invites_managers(&self) -> bool {
        self.auth
            .as_ref()
            .and_then(|a| a.invites.as_ref())
            .and_then(|i| i.managers)
            .unwrap_or(false)
    }

    /// `auth.login.max_delay`. Absent config or an absent key means the
    /// default; zero means the throttle is off.
    pub fn auth_login_max_delay(&self) -> std::time::Duration {
        std::time::Duration::from_secs(
            self.auth
                .as_ref()
                .and_then(|a| a.login.as_ref())
                .and_then(|l| l.max_delay)
                .unwrap_or(DEFAULT_LOGIN_MAX_DELAY_SECS),
        )
    }
}

/// Which side of the one-truth-per-domain rule a domain lives on: files on
/// disk (the default) or the database.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DomainKind {
    /// Engrams are markdown files on disk; the database is a derived index.
    #[default]
    File,
    /// Engrams live only in the database; there is no filesystem root. Portable
    /// and scale-out friendly, and `crystalline domain export` hands the files
    /// back at any time.
    Virtual,
}

impl DomainKind {
    /// Whether this is the default file kind. Used to keep `kind` out of a
    /// serialized file-domain entry so old configs round-trip byte-for-byte.
    pub fn is_file(&self) -> bool {
        matches!(self, DomainKind::File)
    }

    /// Parse the stored discriminator string a backend keeps in its `domain`
    /// table (`file` or `virtual`); any unknown value reads back as `File`.
    pub fn from_stored(s: &str) -> DomainKind {
        match s {
            "virtual" => DomainKind::Virtual,
            _ => DomainKind::File,
        }
    }
}

/// A registered domain. A file domain carries its root `path`; a virtual domain
/// carries no path and elects the database as its source of truth.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DomainEntry {
    /// The domain kind. Absent (the default `file`) is never serialized, so a
    /// file-domain entry writes only its `path` exactly as before.
    #[serde(default, skip_serializing_if = "DomainKind::is_file")]
    pub kind: DomainKind,
    /// The domain root path. Present for a file domain, absent for a virtual
    /// domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The GitHub repository this domain syncs with, absent for a domain with
    /// no origin (the common case, and every domain predating this feature).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<OriginConfig>,
    /// Whether, and which of, this domain's declared artifacts are provisioned
    /// into harnesses (see [`Provision`]). Absent means undecided: the
    /// domain's artifacts are surfaced as awaiting a decision but nothing
    /// installs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provision: Option<Provision>,
    /// How this domain takes changes. Absent is the direct domain everybody
    /// has always had: a write lands in the folder or the database straight
    /// away. [`ReviewMode::Overlay`] is review mode, where every write joins
    /// the writing actor's own private draft instead, and the folder goes on
    /// saying what the team reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewMode>,
    /// How this domain got its name: explicitly named at registration, or
    /// derived from the repository or folder default. Absent means this
    /// domain was registered before 0.20.0 and has not been inferred yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_origin: Option<NameOrigin>,
    /// Former names this domain answered to on this machine. Machine-local,
    /// input only: a link written with one of these still resolves, but
    /// nothing here is ever written back to a MANIFEST or shared with a team.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// The last canonical name this machine adopted for this domain. Kept so
    /// a later change to the canonical name (a MANIFEST `domain_name` edit)
    /// is detected: the previous value in this field becomes a new alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_seen: Option<String>,
    /// The rename a sync saw and a person has not settled yet: an explicit
    /// domain's MANIFEST `domain_name` changed, the local name was kept and
    /// the old canonical name became an alias. Machine-local like
    /// `aliases`: every instance asks its own question once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_question: Option<RenameQuestion>,
}

/// A rename a sync adopted for an explicit domain, waiting for a person to
/// finish it (respell the links) or keep the links as they are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameQuestion {
    /// The canonical name this machine had seen before the change.
    pub from: String,
    /// The canonical name the MANIFEST declares now.
    pub to: String,
    /// When the change was seen, as RFC 3339 text.
    pub seen_at: String,
    /// How a person answered, absent while the question is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<RenameAnswer>,
}

/// How a person settled a [`RenameQuestion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenameAnswer {
    /// The links keep the old spelling; the alias stays.
    Keep,
    /// The links were respelled to the new name.
    Finished,
}

/// How a domain came to have the name it is registered under: named on
/// purpose, or worked out from the repository or folder default. Recorded at
/// every registration; an entry from before 0.20.0 carries `None` until it is
/// inferred once (see `infer_name_origin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NameOrigin {
    /// The name was given on purpose: typed on the command line, sent by a
    /// caller, or set by an environment variable.
    Explicit,
    /// The name was worked out for the caller: the MANIFEST's `domain_name`,
    /// the repository's default name, or the folder name.
    Derived,
}

/// How a domain takes changes.
///
/// One value today, and it is still an enum rather than a flag: "does this
/// domain review changes" is a question about the shape of the workflow, and a
/// later shape (a queue, a maintainer approval) is a second value here rather
/// than a second boolean beside the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewMode {
    /// Every actor writes into their own draft overlay and the folder on disk
    /// only ever moves when reviewed work is pulled into it.
    Overlay,
}

impl DomainEntry {
    /// A file-backed domain entry rooted at `path`, with no origin.
    pub fn file(path: impl Into<PathBuf>) -> DomainEntry {
        DomainEntry {
            kind: DomainKind::File,
            path: Some(path.into()),
            origin: None,
            provision: None,
            review: None,
            name_origin: None,
            aliases: Vec::new(),
            canonical_seen: None,
            rename_question: None,
        }
    }

    /// A virtual domain entry (database-backed, no path, no origin).
    pub fn virtual_domain() -> DomainEntry {
        DomainEntry {
            kind: DomainKind::Virtual,
            path: None,
            origin: None,
            provision: None,
            review: None,
            name_origin: None,
            aliases: Vec::new(),
            canonical_seen: None,
            rename_question: None,
        }
    }

    /// Records how this domain got its name. Used at registration, once
    /// `name_origin` is known: [`NameOrigin::Explicit`] for a name given on
    /// purpose, [`NameOrigin::Derived`] for one worked out for the caller.
    pub fn with_name_origin(mut self, origin: NameOrigin) -> DomainEntry {
        self.name_origin = Some(origin);
        self
    }

    /// Whether this domain keeps its engrams in the database rather than on disk.
    pub fn is_virtual(&self) -> bool {
        matches!(self.kind, DomainKind::Virtual)
    }

    /// Whether this domain reviews changes before they land: every write joins
    /// the writing actor's own draft overlay and the folder on disk stays equal
    /// to what the team reviewed.
    ///
    /// The one question every write and every read asks, so it is asked here
    /// rather than matched on the mode at each call site - a second mode later
    /// answers it without moving any of them.
    pub fn is_overlay(&self) -> bool {
        matches!(self.review, Some(ReviewMode::Overlay))
    }

    /// The tilde-expanded filesystem root for a file domain, or `None` for a
    /// virtual domain (which has no path).
    pub fn file_path(&self) -> Option<PathBuf> {
        self.path
            .as_ref()
            .map(|p| expand_tilde(&p.to_string_lossy()))
    }
}

/// Which GitHub repository, subfolder and branch a domain syncs with. Present
/// only on domains added with an origin; a plain local domain has none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OriginConfig {
    /// The repository, `owner/name`.
    pub repo: String,
    /// The subfolder within the repository that is the domain root. Absent
    /// means the domain root is the repository root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The branch this domain tracks. Absent means `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// A per-domain override for how often the daemon polls this origin,
    /// taking priority over `github.poll_secs`. Absent defers to the global
    /// setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_secs: Option<u64>,
}

impl OriginConfig {
    /// The effective branch this domain tracks: the configured `branch`, or
    /// `main` when absent.
    pub fn branch(&self) -> &str {
        self.branch.as_deref().unwrap_or("main")
    }
}

/// Which storage backend backs the derived index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseBackend {
    /// The embedded Turso (SQLite-compatible) backend. The default.
    #[default]
    Turso,
    /// An external PostgreSQL backend.
    Postgres,
}

/// The `database` block: which backend backs the derived index and, for
/// PostgreSQL, its connection URL.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DatabaseConfig {
    /// The storage backend. Absent means Turso.
    #[serde(default)]
    pub backend: DatabaseBackend,
    /// The backend URL. Required for Postgres (`postgres://` or `postgresql://`);
    /// an optional file-path override for Turso, secondary to the `--db` flag
    /// and the default `index.db` path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The Postgres schema every connection routes to (`search_path`). Absent
    /// means the database default. Ignored on Turso. Must pass
    /// [`validate_schema_name`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Sign in to the Postgres database with an RDS IAM authentication token
    /// instead of a password. Absent means off. Only valid with the postgres
    /// backend; the URL then names the user and no password, and its
    /// `sslmode` must be `verify-ca` or `verify-full`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iam_auth: Option<bool>,
    /// The AWS Region the IAM token is signed for. Absent means the Region in
    /// the RDS host name, then the AWS default chain's Region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iam_region: Option<String>,
    /// The host (and optional `:port`) the IAM token is signed for, when the
    /// URL names another one: a custom DNS name or a tunnel. Absent means the
    /// host and port the connection uses. Must pass [`validate_iam_host`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iam_host: Option<String>,
}

/// Check an `iam_host` value: a host name, an IPv4 address or an IPv6
/// address in brackets, optionally followed by `:port` (1 to 65535). Nothing
/// else, because the value becomes part of the URL the token signs.
pub fn validate_iam_host(s: &str) -> Result<(), ConfigError> {
    if split_iam_host(s).is_some() {
        Ok(())
    } else {
        Err(ConfigError::Database(format!(
            "the database iam_host '{s}' is not a host: use a host name, an IPv4 address or an IPv6 address in brackets such as [::1], optionally followed by :port"
        )))
    }
}

/// The host and the port of an `iam_host` value, or `None` when it is not
/// one ([`validate_iam_host`]). The port is `None` when the value names none.
pub fn split_iam_host(s: &str) -> Option<(&str, Option<u16>)> {
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &s[..close + 2];
        let after = &rest[close + 1..];
        let inner = &rest[..close];
        inner.parse::<std::net::Ipv6Addr>().ok()?;
        match after {
            "" => (host, None),
            p => (host, Some(p.strip_prefix(':')?)),
        }
    } else {
        match s.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (s, None),
        }
    };
    if !host.starts_with('[') {
        let name_like = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
        if !name_like {
            return None;
        }
        // A name that ends in a number must be an IPv4 address, so
        // `1.2.3.4.5` or `256.0.0.1` is refused (as the URL parser would).
        let last = host.trim_end_matches('.').rsplit('.').next().unwrap_or("");
        if last.bytes().all(|b| b.is_ascii_digit()) && host.parse::<std::net::Ipv4Addr>().is_err() {
            return None;
        }
    }
    let port = match port {
        None => None,
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            match p.parse::<u16>() {
                Ok(0) | Err(_) => return None,
                Ok(n) => Some(n),
            }
        }
    };
    Some((host, port))
}

/// Check a Postgres schema name: a plain identifier of lowercase ASCII
/// letters, digits and `_`, not starting with a digit, at most 63 bytes
/// (`[a-z_][a-z0-9_]{0,62}`).
pub fn validate_schema_name(s: &str) -> Result<(), ConfigError> {
    let bytes = s.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= 63
        && (bytes[0].is_ascii_lowercase() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_');
    if ok {
        Ok(())
    } else {
        Err(ConfigError::Database(format!(
            "the database schema '{s}' is not a plain identifier: use lowercase letters, digits and _, not starting with a digit, at most 63 bytes"
        )))
    }
}

/// Hand-written for the reason [`OidcConfig`]'s is: a Postgres URL carries the
/// database password in it, in cleartext, and a derived `Debug` would put it
/// in whatever log line or panic message printed the config. Nothing prints
/// one today - the settings registry already masks `database.url` - and a
/// `{:?}` away is exactly the distance this mask exists to close.
///
/// The backend renders as-is, so what a reader wants from a debug print (which
/// store is behind this instance) survives; whether a URL is configured
/// survives too, since a file path override reads as `(set)` and an absent one
/// as `None`.
impl std::fmt::Debug for DatabaseConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseConfig")
            .field("backend", &self.backend)
            .field("url", &self.url.as_ref().map(|_| SECRET_DISPLAY))
            .field("schema", &self.schema)
            .field("iam_auth", &self.iam_auth)
            .field("iam_region", &self.iam_region)
            .field("iam_host", &self.iam_host)
            .finish()
    }
}

impl DatabaseConfig {
    /// Validate the backend and URL combination. Called at store-factory time,
    /// not at config parse time, so `verify` and `prompt` never trip on it. A
    /// Postgres backend requires a non-empty URL beginning `postgres://` or
    /// `postgresql://`; a Turso backend accepts any URL as a file-path override.
    pub fn validate(&self) -> Result<(), ConfigError> {
        // A schema is only read on Postgres, so a stray one on Turso is not
        // an error.
        if self.backend == DatabaseBackend::Postgres
            && let Some(schema) = self.schema.as_deref()
        {
            validate_schema_name(schema)?;
        }
        // IAM sign-in exists only for Postgres. The host shape is checked
        // here, before anything signs; what the URL itself must look like
        // (a user, no password, a verifying sslmode) is checked where it is
        // parsed the way a connect parses it, in crystalline-index.
        if self.iam_auth == Some(true) && self.backend != DatabaseBackend::Postgres {
            return Err(ConfigError::Database(
                "database.iam_auth needs the postgres backend".to_string(),
            ));
        }
        if self.backend == DatabaseBackend::Postgres
            && let Some(host) = self.iam_host.as_deref()
        {
            validate_iam_host(host)?;
        }
        if self.backend == DatabaseBackend::Postgres {
            match self.url.as_deref() {
                Some(u) if u.starts_with("postgres://") || u.starts_with("postgresql://") => Ok(()),
                Some(_) => Err(ConfigError::Database(
                    "the postgres backend requires a url beginning postgres:// or postgresql://"
                        .to_string(),
                )),
                None => Err(ConfigError::Database(
                    "the postgres backend requires a url".to_string(),
                )),
            }
        } else {
            Ok(())
        }
    }
}

/// The `github` block: whether team collaboration through GitHub is turned
/// on and its provider settings. Reads like a settings-page section - see the
/// `configure` tool, which exposes exactly these keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GitHubConfig {
    /// Turns GitHub collaboration on or off. Absent means off: no
    /// collaboration tools are shown and the origin poller never runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// How often the daemon polls origins in the background, in seconds.
    /// Absent means 300.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_secs: Option<u64>,
    /// Whether shares may use GitHub's stacked pull requests where the forge
    /// serves them. Absent means yes; `false` forces the single living
    /// proposal behavior everywhere. See the `configure` tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacks: Option<bool>,
    /// Whose GitHub identity shares run under, `instance` or `personal`.
    /// Absent means `personal` with a GitHub App configured and `instance`
    /// without one ([`EffectiveShareIdentity`]). Read through
    /// [`GlobalConfig::github_share_identity_setting`], which is tolerant of a value
    /// it does not know; the settings registry refuses one on a write. See
    /// the `configure` tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_identity: Option<String>,
    /// The Crystalline account whose connected GitHub identity agent shares
    /// over HTTP MCP run under in personal mode. Absent means those shares are
    /// refused. With a GitHub App it is also the account the MCP open tier
    /// acts as on a domain GitHub governs. Read through
    /// [`GlobalConfig::github_agent_identity`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_identity: Option<String>,
    /// The GitHub API base URL, for a GitHub Enterprise Server instance.
    /// Absent means `https://api.github.com`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_url: Option<String>,
    /// A self-hosted OAuth App client id, overriding the embedded default.
    /// Needed only for a GitHub Enterprise Server deployment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
}

/// How shares are credentialed: one instance token, or each person's own.
///
/// The value set of the `github.share_identity` setting. A config says only
/// what the key holds ([`GlobalConfig::github_share_identity_setting`]); the
/// mode in effect is an [`EffectiveShareIdentity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareIdentityMode {
    /// One credential performs every read and every write against an origin:
    /// the connected instance token, or the GitHub App.
    Instance,
    /// Reads stay on the instance credential; every origin write runs on the
    /// acting person's own connected GitHub identity, and a person without one
    /// is refused rather than falling back.
    Personal,
}

impl ShareIdentityMode {
    /// The setting's own spelling of this mode, for display and for writing
    /// the value back into a config.
    pub fn as_str(self) -> &'static str {
        match self {
            ShareIdentityMode::Instance => "instance",
            ShareIdentityMode::Personal => "personal",
        }
    }
}

/// What is known about this instance's GitHub App, as far as the share identity
/// default cares. Plain facts: finding them out is the engine's and the CLI's
/// job, and core reads no store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GithubAppPresence {
    /// No App is configured.
    None,
    /// An App is configured, usable or not.
    Configured,
    /// An App may be saved and has not been read yet.
    Loading,
    /// An App would be sealed in the Postgres database, which this process
    /// does not read (a report without the key or the vault): not checked.
    Sealed,
}

/// Why a [`EffectiveShareIdentity`] holds its mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareIdentityReason {
    /// `github.share_identity` is set.
    Setting,
    /// The key is absent and no App is configured.
    NoApp,
    /// The key is absent and an App is configured.
    App,
    /// The key is absent and an App may be saved but has not been read: the
    /// narrower share gate holds until it has.
    AppLoading,
    /// The key is absent and whether an App is saved was not checked: it
    /// would be sealed in the database, which a report does not read.
    AppSealed,
}

/// The share identity mode in effect, and why. The single rule every reader
/// goes through: an explicit key always wins, else `personal` with a GitHub App
/// configured and `instance` without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectiveShareIdentity {
    /// The mode in effect.
    pub mode: ShareIdentityMode,
    /// Why this is the mode.
    pub reason: ShareIdentityReason,
}

impl EffectiveShareIdentity {
    /// The mode for what the key says and what is known about the App.
    pub fn resolve(
        setting: Option<ShareIdentityMode>,
        app: GithubAppPresence,
    ) -> EffectiveShareIdentity {
        let (mode, reason) = match (setting, app) {
            (Some(mode), _) => (mode, ShareIdentityReason::Setting),
            (None, GithubAppPresence::None) => {
                (ShareIdentityMode::Instance, ShareIdentityReason::NoApp)
            }
            (None, GithubAppPresence::Configured) => {
                (ShareIdentityMode::Personal, ShareIdentityReason::App)
            }
            (None, GithubAppPresence::Loading) => {
                (ShareIdentityMode::Instance, ShareIdentityReason::AppLoading)
            }
            (None, GithubAppPresence::Sealed) => {
                (ShareIdentityMode::Instance, ShareIdentityReason::AppSealed)
            }
        };
        EffectiveShareIdentity { mode, reason }
    }

    /// Whether the mode came from the default rather than the key.
    pub fn is_default(&self) -> bool {
        self.reason != ShareIdentityReason::Setting
    }

    /// The reason in words, for a status report an admin reads.
    pub fn reason_text(&self) -> &'static str {
        match self.reason {
            ShareIdentityReason::Setting => "set by github.share_identity",
            ShareIdentityReason::NoApp => "default, because no GitHub App is configured",
            ShareIdentityReason::App => "default, because a GitHub App is configured",
            ShareIdentityReason::AppLoading => "default, until the GitHub App has been read",
            ShareIdentityReason::AppSealed => "sealed in the database (not checked)",
        }
    }

    /// Whether the mode is known: false when it would depend on a GitHub App
    /// sealed in the database, which was not read. A report then says so
    /// instead of naming a mode.
    pub fn is_checked(&self) -> bool {
        self.reason != ShareIdentityReason::AppSealed
    }
}

/// The `skills` block: whether this server serves the agent skills it ships.
/// Reads like a settings-page section - see the `configure` tool, which
/// exposes exactly these keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SkillsConfig {
    /// Serve the shipped agent skills over MCP: the `skills` tool, the
    /// `skill://` resources and the onboarding and connector prompts. Absent
    /// means [`SkillsServe::Auto`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serve: Option<SkillsServe>,
    /// Per harness, how its skills are delivered: `on` (over MCP), `off` (as
    /// files) or `auto` (decided from evidence), keyed by harness id such as
    /// `claude-code`. A key that is no harness id is ignored. Absent means
    /// `auto`. Edit config.yaml; it is not a `configure` key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<std::collections::BTreeMap<String, crate::harness::SkillDeliveryOverride>>,
}

/// How a server decides whether to serve its shipped agent skills over MCP,
/// the value set of the `skills.serve` setting.
///
/// The setting used to be a plain boolean and every existing config still
/// parses: `true` deserializes to [`SkillsServe::Always`] and `false` to
/// [`SkillsServe::Never`], and both serialize back as the booleans they came
/// in as, so a round trip never rewrites a config that was never changed.
/// Only [`SkillsServe::Auto`], the new default, is written as a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillsServe {
    /// Decide per connection: a local (stdio) client that this machine's
    /// install receipt knows as an onboarded harness with session hooks wired
    /// gets the routing block from its own hook, and one that also gets the
    /// skills as files has them already, so the served surface and the full
    /// instructions block would duplicate what it has. Every other client
    /// (an HTTP session, an unrecognized client, a harness installed with
    /// hooks skipped, a machine with no receipt) gets the full surface.
    Auto,
    /// Always serve the full surface, whoever connects.
    Always,
    /// Never serve it: the `skills` tool, the `skill://` resource list and the
    /// prompt list stay empty for every connection, while direct reads keep
    /// answering (hidden, not disabled). Onboarding instructions are
    /// unaffected: this setting gates skill serving, not the routing block.
    Never,
}

impl SkillsServe {
    /// The setting's canonical spelling, `auto`, `true` or `false`.
    pub fn as_str(self) -> &'static str {
        match self {
            SkillsServe::Auto => "auto",
            SkillsServe::Always => "true",
            SkillsServe::Never => "false",
        }
    }

    /// Parse the canonical spelling, or `None` for anything else. Booleans are
    /// accepted as their own spellings, which is what keeps a config written
    /// before the setting became tri-state working unchanged.
    pub fn parse(value: &str) -> Option<SkillsServe> {
        match value {
            "auto" => Some(SkillsServe::Auto),
            "true" => Some(SkillsServe::Always),
            "false" => Some(SkillsServe::Never),
            _ => None,
        }
    }
}

impl Serialize for SkillsServe {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            SkillsServe::Auto => serializer.serialize_str("auto"),
            SkillsServe::Always => serializer.serialize_bool(true),
            SkillsServe::Never => serializer.serialize_bool(false),
        }
    }
}

impl<'de> Deserialize<'de> for SkillsServe {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<SkillsServe, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Bool(bool),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Bool(true) => Ok(SkillsServe::Always),
            Raw::Bool(false) => Ok(SkillsServe::Never),
            Raw::Text(text) => SkillsServe::parse(text.trim()).ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "skills.serve must be auto, true or false, got '{text}'"
                ))
            }),
        }
    }
}

/// The `index` block: whether Crystalline keeps a generated `index.md` in
/// every folder of a file domain. Reads like a settings-page section - see the
/// `configure` tool, which exposes exactly these keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IndexConfig {
    /// Keep a generated OKF `index.md` in every folder of a file domain, so
    /// the knowledge navigates statically without Crystalline. Absent means
    /// on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<bool>,
}

/// Capture-time advisory configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CaptureConfig {
    /// Whether a write or content edit receipt carries the `similar` list of
    /// the nearest existing engrams. Absent means on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similar: Option<bool>,
}

/// The profile `evolve.contradictions` takes when the key is absent. Off
/// until the measurement says otherwise and Jordi agrees.
pub const DEFAULT_EVOLVE_CONTRADICTIONS: &str = "off";

/// The `evolve` block: what the daemon does for the sweep between sweeps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvolveConfig {
    /// The contradiction check's profile. Absent means the default; an
    /// explicit `off` is kept, so a later default never overrides it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contradictions: Option<String>,
}

/// The `recall` block: what the per-prompt hook hands the agent. Reads like a
/// settings-page section - see the `configure` tool, which exposes exactly
/// these keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecallConfig {
    /// Whether the per-prompt hook speaks at all. Absent means on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// How many engrams one prompt may be handed, 1 to 5. Absent means 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// The hybrid score an engram must reach, 0.0 to 1.0. Absent means 0.69.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_score: Option<f64>,
}

/// `recall.limit`'s default: how many engrams the per-prompt hook may hand
/// the agent at once when the setting is absent.
pub const DEFAULT_RECALL_LIMIT: u64 = 3;

/// `recall.min_score`'s default: the hybrid score an engram must reach before
/// the per-prompt hook names it when the setting is absent. Derived, not
/// measured, for the granite embedding model: search's own semantic floor
/// moved from 0.55 to 0.78 under granite, and this floor is
/// `0.85 * (0.78 + 0.04) = 0.697`, rounded down to 0.69 the way the spec
/// rounds its own bge-era `0.5015` down to `0.50`. See
/// `research/2026-09-22-granite-thresholds.md`.
pub const DEFAULT_RECALL_MIN_SCORE: f64 = 0.69;

/// The `remote` block: how the local daemon treats its connected servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteConfig {
    /// How long a call over all domains waits for each server, in
    /// milliseconds, 100 to 60000. Absent means 3000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// `remote.deadline_ms`'s default: three seconds per server for a call over
/// all domains, after which the server's domains are left out of that answer
/// and named.
pub const DEFAULT_REMOTE_DEADLINE_MS: u64 = 3000;

/// The `identity` block: who Crystalline records as the writer of an engram.
/// Reads like a settings-page section - see the `configure` tool, which
/// exposes exactly these keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IdentityConfig {
    /// The OKF actor written as `generated.by` on every write, overriding the
    /// identity derived from the connected client. Follows the OKF actor
    /// convention: `name/version` for an agent, `human:name` for a person and
    /// `process:name` for an automated job. Absent means no override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

/// `auth.max_users`'s default: how many accounts external provisioning may
/// mint in total when the setting is absent - the trusted header, the
/// forward-auth headers and single sign-on all count against the one cap.
/// Beside [`AuthConfig`] rather than buried in
/// [`GlobalConfig::auth_max_users`] so a caller that needs the number without
/// a config in hand (a test, a settings default) has it too.
pub const DEFAULT_MAX_USERS: usize = 100;

/// `auth.login.free_attempts`'s default: how many consecutive failures a name
/// may make before the delay starts.
pub const DEFAULT_LOGIN_FREE_ATTEMPTS: u32 = 3;

/// `auth.login.max_delay`'s default, in seconds. The delay doubles from one
/// second up to this; past it a refusal is sent instead of a longer nap. Zero
/// turns the throttle off, which is why there is no separate enabled flag.
pub const DEFAULT_LOGIN_MAX_DELAY_SECS: u64 = 8;

/// The `auth` block: how the served API identifies a caller. Reads like a
/// settings-page section - see the `configure` tool, which exposes exactly
/// these keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthConfig {
    /// The request header a trusted reverse proxy sets to name the
    /// authenticated user. Absent means the trusted-header path is off and no
    /// header is believed. Only safe when a proxy in front of Crystalline
    /// strips the header from client requests and sets it itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_header: Option<String>,
    /// Trust the forward-auth quartet a reverse proxy sets - `Remote-User`,
    /// `Remote-Name`, `Remote-Email` and `Remote-Groups` - to name the
    /// authenticated user. Absent means off, and no such header is believed.
    /// Only safe where Crystalline is unreachable except through that proxy
    /// and the proxy strips client-supplied copies of the headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_headers: Option<bool>,
    /// Serve requests that carry no identity at all. Absent means off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anonymous: Option<bool>,
    /// Require every MCP connection over HTTP to authenticate with a personal
    /// MCP token. Absent means on where the HTTP endpoint binds an address
    /// other machines can reach and off on loopback; see [`McpAuth`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<bool>,
    /// Serve OAuth for MCP clients: the well-known metadata, dynamic client
    /// registration, authorization with a consent page and a token endpoint,
    /// so a hosted client such as Claude.ai connects without a pasted token.
    /// Requires `auth.mcp`, since the tokens it issues are checked at that
    /// gate. Absent follows `auth.mcp` where the UI is served, so a shared
    /// instance with agents authenticating and a consent page to show them
    /// gets OAuth without asking; `false` turns it off and `true` insists,
    /// and the startup guards refuse to serve where an explicit `true` cannot
    /// be met. See [`McpAuth::oauth`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<bool>,
    /// `auth.max_users`. How many accounts external provisioning may mint in
    /// total - the trusted header, the forward-auth headers and single sign-on
    /// all count against the one cap; absent means the default of 100. A new
    /// invite link is refused once the accounts plus the pending links reach
    /// it, and redeeming a link that makes an account is refused once the
    /// accounts reach it. Only minting a new account (or a new invite link)
    /// is capped, and the `crystalline users` CLI is never capped at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_users: Option<u32>,
    /// The single sign-on block. Absent means SSO is off and only the local
    /// accounts sign in; present means an OpenID Connect provider is offered
    /// beside them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oidc: Option<OidcConfig>,
    /// The sign-in throttle block. Absent means the defaults, which is a
    /// throttle that is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<LoginConfig>,
    /// The invite links block. Absent means the defaults: only admins make
    /// invite links.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invites: Option<InvitesConfig>,
}

/// The `auth.invites` block: who besides an admin may make invite links.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InvitesConfig {
    /// Whether the owner or a manager of a private domain may make invite
    /// links to that domain, giving instance role `none` and a membership
    /// level not above their own. Absent means off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managers: Option<bool>,
}

/// The `auth.login` block: what repeated failed sign-ins for one name cost.
///
/// A block of its own rather than two flat keys on [`AuthConfig`], so the
/// config file reads the way the setting keys are spelled - `auth.login.*`,
/// exactly as `auth.oidc.*` does.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LoginConfig {
    /// How many consecutive failed sign-ins a name may make before each
    /// further one is delayed. Absent means
    /// [`DEFAULT_LOGIN_FREE_ATTEMPTS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_attempts: Option<u32>,
    /// How long the escalating delay may grow, in seconds, before a refusal
    /// is sent instead of a longer nap. `0` turns the throttle off entirely.
    /// Absent means [`DEFAULT_LOGIN_MAX_DELAY_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delay: Option<u64>,
}

/// The `auth.oidc` block: one OpenID Connect provider Crystalline signs people
/// in against, on top of - never instead of - the local accounts. Every field
/// is optional at this layer so a half-configured provider is a config a
/// person can keep editing rather than a file that refuses to load; the
/// relying party is what insists on a complete set before it offers the
/// button.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OidcConfig {
    /// The provider's issuer url, the one discovery appends
    /// `/.well-known/openid-configuration` to. Tenant-specific where the
    /// provider is: `https://login.microsoftonline.com/<tenant-id>/v2.0`, not
    /// the tenant-independent template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// The client id (application id) the provider issued for this
    /// Crystalline instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The client secret that goes with the client id. A credential: it is
    /// stored here but never rendered back, and `CRYSTALLINE_AUTH_OIDC_CLIENT_SECRET`
    /// supplies it instead where a deployment keeps secrets out of the config
    /// file entirely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// The provider's display name, the label on the sign-in button. Absent
    /// means the generic wording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The scopes requested at authorization, space separated. Absent means
    /// the standard set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<String>,
    /// The role an account provisioned through this provider is created at:
    /// `viewer`, `editor` or `admin`. Absent means the least privileged one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_role: Option<String>,
    /// The address the provider sends the browser back to, used verbatim
    /// instead of the one derived from a request's `Host` and forwarded
    /// scheme. Absent means derive it, which is right wherever the browser
    /// reaches this instance at the address the request says it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

/// What a credential renders as wherever a config is displayed instead of
/// its value: whether one is configured, and nothing more. The settings
/// registry, the environment overlay and this module's own `Debug` impls all
/// share it, so a secret reads the same in `config show`, in `doctor` and in
/// a log line.
pub const SECRET_DISPLAY: &str = "(set)";

/// Hand-written so the client secret cannot reach a log line or a panic
/// message through a careless `{:?}`: the struct that holds the credential
/// masks it unconditionally rather than trusting every future caller (a
/// relying-party struct that derives `Debug`, say) to remember not to print
/// it. Every other field renders as-is, so the render stays diagnosable.
impl std::fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcConfig")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| SECRET_DISPLAY),
            )
            .field("name", &self.name)
            .field("scopes", &self.scopes)
            .field("default_role", &self.default_role)
            .field("redirect_uri", &self.redirect_uri)
            .finish()
    }
}

/// `update.min_age_hours`'s default: a release is offered one day after it
/// is published.
pub const DEFAULT_UPDATE_MIN_AGE_HOURS: u32 = 24;

/// The largest `update.min_age_hours` a setter accepts: thirty days. A larger
/// value would keep the age gate shut for practical purposes.
pub const MAX_UPDATE_MIN_AGE_HOURS: u32 = 720;

/// The `update` block: the opt-in daily check for a new release.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateConfig {
    /// Whether the daemon checks once a day. Absent means off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<bool>,
    /// How many hours a release must be old before it is offered, 0 to 720.
    /// Absent means 24.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_hours: Option<u32>,
}

/// The `reflection` block: what a Reflection page may draw on from other
/// domains.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReflectionConfig {
    /// `reflection.cite_shared`. Absent means [`CiteShared::On`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cite_shared: Option<CiteShared>,
    /// `reflection.backup_sources`. Absent means [`BackupSources::Full`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_sources: Option<BackupSources>,
}

/// `reflection.cite_shared`: whether the readers who read a domain's
/// Reflection but not its engrams (an account at knowledge `none` with a
/// Reflection level) keep a page of it from citing a shared domain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiteShared {
    /// They do not: a page is a curated view those readers are meant to
    /// see, so a page covers a shared domain every reader of its engrams
    /// reads.
    #[default]
    On,
    /// They do: every reader of the page must read the source's engrams.
    Off,
}

impl CiteShared {
    /// The setting's spelling, `on` or `off`.
    pub fn as_str(self) -> &'static str {
        match self {
            CiteShared::On => "on",
            CiteShared::Off => "off",
        }
    }

    /// Parse the setting's spelling, or `None` for anything else.
    pub fn parse(value: &str) -> Option<CiteShared> {
        match value {
            "on" => Some(CiteShared::On),
            "off" => Some(CiteShared::Off),
            _ => None,
        }
    }
}

/// `reflection.backup_sources`: what happens to a page backed up to a
/// GitHub repository that cites a domain some reader of that repository
/// may not read (a local or a virtual domain, or a repository with readers
/// the page's repository lacks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupSources {
    /// The write is allowed and the page is backed up like any other.
    #[default]
    Full,
    /// The write is allowed and the page is served, but the backup leaves
    /// it out.
    HoldBack,
    /// The write is refused, and a page that cites such a domain anyway is
    /// held back from the backup and named in the queue.
    Refuse,
}

impl BackupSources {
    /// The setting's spelling, `full`, `hold_back` or `refuse`.
    pub fn as_str(self) -> &'static str {
        match self {
            BackupSources::Full => "full",
            BackupSources::HoldBack => "hold_back",
            BackupSources::Refuse => "refuse",
        }
    }

    /// Parse the setting's spelling, or `None` for anything else.
    pub fn parse(value: &str) -> Option<BackupSources> {
        match value {
            "full" => Some(BackupSources::Full),
            "hold_back" => Some(BackupSources::HoldBack),
            "refuse" => Some(BackupSources::Refuse),
            _ => None,
        }
    }
}

/// `automation.evolve_threshold`'s default: the number of open maintenance
/// findings at which the evolve loop counts as due.
pub const DEFAULT_EVOLVE_THRESHOLD: u64 = 20;

/// Settings for the headless reflect and evolve loops.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AutomationConfig {
    /// Where and how the instance sends a signed webhook when loop work is
    /// waiting. Absent means it sends none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<WebhookConfig>,
    /// How many mechanical maintenance findings make the evolve trigger send
    /// its webhook; a run is due from the first one. Absent means
    /// [`DEFAULT_EVOLVE_THRESHOLD`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evolve_threshold: Option<u64>,
}

/// The webhook an instance sends when loop work is waiting.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WebhookConfig {
    /// The address the webhook is posted to. Absent means none is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The secret the body is signed with. A credential: stored here but
    /// never rendered back, and `CRYSTALLINE_AUTOMATION_WEBHOOK_SECRET`
    /// (or its `_FILE` form) supplies it where a deployment keeps secrets out
    /// of the config file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// Hand-written so the signing secret cannot reach a log line or a panic
/// message through a careless `{:?}`, like [`OidcConfig`].
impl std::fmt::Debug for WebhookConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookConfig")
            .field("url", &self.url)
            .field("secret", &self.secret.as_ref().map(|_| SECRET_DISPLAY))
            .finish()
    }
}

/// The default HTTP bind address: where the endpoint comes up when nothing
/// asks for another one, which is the plain `crystalline serve` case too.
pub const DEFAULT_HTTP_ADDR: &str = "127.0.0.1:7411";

/// Whether an HTTP bind address is loopback only: an IP in 127.0.0.0/8, `::1`,
/// or the name `localhost`. Every other address is one other machines can
/// reach: `0.0.0.0`, `::`, a LAN address and any other host name, because a
/// name can resolve to anything.
pub fn bind_is_loopback(addr: &str) -> bool {
    if let Ok(socket) = addr.parse::<std::net::SocketAddr>() {
        return socket.ip().to_canonical().is_loopback();
    }
    let host = addr.rsplit_once(':').map(|(h, _)| h).unwrap_or(addr);
    host_is_loopback(host)
}

/// Whether a bare host (an IP, `[v6]` or a name) is loopback: 127.0.0.0/8,
/// `::1` (an IPv4-mapped loopback included) or `localhost`.
fn host_is_loopback(host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.to_canonical().is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

/// The host of `service.public_url` when it names a machine other than this
/// one: `None` when unset, unparseable, or loopback. A server published at
/// such a host sits behind a reverse proxy other machines reach, even when
/// it binds loopback itself.
pub fn public_url_host(public_url: Option<&str>) -> Option<String> {
    let url = url::Url::parse(public_url?.trim()).ok()?;
    let host = url.host_str()?.to_string();
    (!host_is_loopback(&host)).then_some(host)
}

/// The effective `auth.mcp`: whether every MCP request over HTTP must sign in.
///
/// An explicit `true` or `false` always wins. Unset, it is on where the HTTP
/// endpoint binds an address other machines can reach ([`bind_is_loopback`]
/// says no), or binds loopback behind a reverse proxy that `service.public_url`
/// names on another machine ([`public_url_host`]). It is off on loopback with
/// no such URL, and with no HTTP endpoint at all, which has no network door. A daemon resolves it once from the address it binds and
/// every reader asks that one answer; see [`GlobalConfig::auth_mcp_configured`]
/// for a caller with no daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuth {
    /// Whether MCP over HTTP needs sign-in.
    pub on: bool,
    /// Whether `auth.mcp` was set (`true`) or this is the default (`false`).
    pub explicit: bool,
    /// The address the HTTP endpoint binds, `None` when it serves no HTTP.
    pub http: Option<String>,
    /// The host of `service.public_url` when it is not loopback: where the
    /// server is published through a reverse proxy. Only the host, never the
    /// full URL. `None` without such a URL or without an HTTP endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
}

impl McpAuth {
    /// Resolve the effective value from the setting and the bound address,
    /// with no public URL.
    pub fn resolve(setting: Option<bool>, http: Option<&str>) -> McpAuth {
        McpAuth::resolve_published(setting, http, None)
    }

    /// Resolve the effective value from the setting, the bound address and
    /// `service.public_url`. A public URL counts only where there is an HTTP
    /// endpoint for a proxy to forward to.
    pub fn resolve_published(
        setting: Option<bool>,
        http: Option<&str>,
        public_url: Option<&str>,
    ) -> McpAuth {
        let published = http.and_then(|_| public_url_host(public_url));
        let mut mcp = McpAuth {
            on: false,
            explicit: setting.is_some(),
            http: http.map(str::to_string),
            published,
        };
        mcp.on = setting.unwrap_or(mcp.reachable());
        mcp
    }

    /// Whether other machines can reach the server: its bind is not
    /// loopback, or it is published at a public URL on another host.
    pub fn reachable(&self) -> bool {
        self.listens_on_network() || self.published.is_some()
    }

    /// Whether the HTTP endpoint binds an address other machines can reach.
    pub fn listens_on_network(&self) -> bool {
        self.http
            .as_deref()
            .is_some_and(|addr| !bind_is_loopback(addr))
    }

    /// Where the value came from: `config` when set, `default` when derived.
    pub fn source(&self) -> &'static str {
        if self.explicit { "config" } else { "default" }
    }

    /// The value for a person: `on (default, listens on 0.0.0.0:7411)`,
    /// `on (default, public URL kb.example.com)`, `on (set)`,
    /// `off (default, loopback)`, `off (default, no HTTP endpoint)` or
    /// `off (set)`. Status, doctor, the Agents page and the start log say it
    /// the same way.
    pub fn display(&self) -> String {
        self.describe(true)
    }

    /// [`McpAuth::display`] without the bind address and the public URL
    /// host, which are operator settings: `on (default, listens on the
    /// network)`, `on (default, public URL)`, `on (set)`,
    /// `off (default, loopback)`, `off (default, no HTTP endpoint)` or
    /// `off (set)`. What the JSON API hands the Agents page, since no REST
    /// answer carries an operator setting.
    pub fn display_without_addresses(&self) -> String {
        self.describe(false)
    }

    fn describe(&self, addresses: bool) -> String {
        let value = if self.on { "on" } else { "off" };
        if self.explicit {
            return format!("{value} (set)");
        }
        match (&self.http, self.listens_on_network(), &self.published) {
            (Some(addr), true, _) if addresses => format!("{value} (default, listens on {addr})"),
            (Some(_), true, _) => format!("{value} (default, listens on the network)"),
            (Some(_), false, Some(host)) if addresses => {
                format!("{value} (default, public URL {host})")
            }
            (Some(_), false, Some(_)) => format!("{value} (default, public URL)"),
            (Some(_), false, None) => format!("{value} (default, loopback)"),
            (None, _, _) => format!("{value} (default, no HTTP endpoint)"),
        }
    }

    /// Whether OAuth is served for MCP clients: `auth.oauth` when set, else
    /// this effective `auth.mcp` where the UI is served. A shared instance
    /// with agents signing in and a consent page to show them gets OAuth
    /// without asking. An explicit `true` insists, and the startup guards
    /// refuse to serve where it cannot be met.
    pub fn oauth(&self, config: &GlobalConfig) -> bool {
        config
            .auth_oauth_setting()
            .unwrap_or_else(|| self.on && config.ui_enabled())
    }
}

/// Service configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceConfig {
    /// The HTTP setting: a bool, or a `host:port` string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpSetting>,
    /// Serve the content API read-only: the five content-mutating tools are
    /// hidden from the MCP surface and refused by the engine, while sync,
    /// reindex, watching and embedding still follow external file changes.
    /// Absent means read-write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// Serve the embedded web UI on the HTTP endpoint. Absent means on: a
    /// daemon with the HTTP transport enabled serves Fluid itself, so a browser
    /// and an agent share one port. False serves the API and MCP only, the
    /// shape a separately deployed Fluid fronts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<bool>,
    /// Serve the JSON API under `/api/v1` on the HTTP endpoint. Absent means
    /// on. False also disables the web UI (a UI without its API can only render
    /// a login error), leaving the MCP endpoint and `/health`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<bool>,
    /// Extra `Host` header values the HTTP transport accepts, on top of the
    /// always-allowed loopback set. This is the DNS-rebinding guard: rmcp
    /// rejects any request whose `Host` is not allowed. A single `*` entry
    /// allows any Host (only safe behind a trusted reverse proxy or firewall).
    /// Absent means loopback-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_hosts: Option<Vec<String>>,
    /// The address people open the Fluid web UI at, used verbatim as the base
    /// of every `web_url` and as the OAuth resource identifier. Absent means
    /// derive it per caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// How the MCP server encodes list-shaped tool results. Absent means
    /// TOON, the token-efficient default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
}

/// The `service.http` value: either enabled/disabled, or a bind address.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HttpSetting {
    /// A boolean toggle.
    Enabled(bool),
    /// An explicit `host:port` bind address.
    Address(String),
}

/// The `service.response_format` value: how the MCP server encodes
/// list-shaped tool results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResponseFormat {
    /// Token-efficient TOON encoding for list-shaped tool results.
    #[default]
    Toon,
    /// Plain compact JSON for every tool result.
    Json,
}

/// The output dimensions a `bedrock` embeddings provider accepts.
pub const BEDROCK_DIMENSIONS: [usize; 4] = [256, 512, 1024, 1536];

/// The `embeddings.acceleration` value: whether the local models may run on
/// a graphics card or through the GPU add-on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Acceleration {
    /// What the machine can do.
    #[default]
    Auto,
    /// The CPU and the built-in engine only, and no GPU add-on.
    Off,
}

impl Acceleration {
    /// The value of this text, or `None` for any other text.
    pub fn parse(text: &str) -> Option<Acceleration> {
        match text.trim() {
            "auto" => Some(Acceleration::Auto),
            "off" => Some(Acceleration::Off),
            _ => None,
        }
    }

    /// The value as the configuration writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Acceleration::Auto => "auto",
            Acceleration::Off => "off",
        }
    }
}

/// Embedding provider configuration.
///
/// A `bedrock` provider is checked when the config loads: its `model` must be
/// set and its `dimensions`, when set, must be one of [`BEDROCK_DIMENSIONS`].
/// The Region is not checked here, because a load never reads the environment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "EmbeddingsConfigRaw")]
pub struct EmbeddingsConfig {
    /// The provider name, for example `local`, `openai-compatible` or `bedrock`.
    /// A block without it means `local`. It and `model` are always written:
    /// versions before 0.43.0 require both.
    pub provider: String,
    /// The model identifier. Empty means the local provider's default model.
    pub model: String,
    /// The endpoint for a remote provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The environment variable holding the API key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// The AWS Region of the Bedrock endpoint. Absent means the AWS chain
    /// decides (`AWS_REGION`, then the profile).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// The output dimension. For `bedrock` one of 256, 512, 1024 or 1536,
    /// default 1024. The other providers ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<usize>,
    /// The most provider calls a minute the background embedding pass may
    /// make on this instance. Absent means no cap, except for `bedrock`, where
    /// absent means 30. Search queries never count against it. Each instance
    /// keeps its own count, so on several pods that share one database the
    /// account sees up to this many calls a minute from every pod.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_requests_per_minute: Option<u32>,
    /// Whether the local models may use a GPU. Both of them follow it, also
    /// while the embedding provider is a remote one. `None` means nobody
    /// chose, which is `auto`; a chosen `auto` is written, so it can stand
    /// over an `off` of another layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceleration: Option<Acceleration>,
}

/// The shape `EmbeddingsConfig` is read in, before its checks run.
#[derive(Deserialize)]
struct EmbeddingsConfigRaw {
    #[serde(default = "default_embeddings_provider")]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    dimensions: Option<usize>,
    /// Read as any value, so a wrong one gets a message that names the key.
    #[serde(default)]
    background_requests_per_minute: Option<serde_json::Value>,
    /// Read as any value, for the same reason.
    #[serde(default)]
    acceleration: Option<serde_json::Value>,
}

fn default_embeddings_provider() -> String {
    "local".to_string()
}

impl TryFrom<EmbeddingsConfigRaw> for EmbeddingsConfig {
    type Error = String;

    fn try_from(raw: EmbeddingsConfigRaw) -> Result<Self, String> {
        let background_requests_per_minute = match raw.background_requests_per_minute {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|n| *n > 0)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| {
                        format!(
                            "embeddings.background_requests_per_minute must be a positive whole number, got {value}"
                        )
                    })?,
            ),
        };
        let acceleration =
            match raw.acceleration {
                None | Some(serde_json::Value::Null) => None,
                Some(value) => Some(value.as_str().and_then(Acceleration::parse).ok_or_else(
                    || format!("embeddings.acceleration must be auto or off, got {value}"),
                )?),
            };
        let config = EmbeddingsConfig {
            provider: raw.provider,
            model: raw.model,
            endpoint: raw.endpoint,
            api_key_env: raw.api_key_env,
            region: raw.region,
            dimensions: raw.dimensions,
            background_requests_per_minute,
            acceleration,
        };
        config.check()?;
        Ok(config)
    }
}

impl EmbeddingsConfig {
    /// Whether the block names no model and keeps the default provider, so it
    /// says nothing about either.
    pub fn names_no_model(&self) -> bool {
        self.model.is_empty() && self.provider == default_embeddings_provider()
    }

    /// The checks a block passes before it is used, wherever it came from:
    /// `config.yaml` runs them when it loads, and the environment overlay runs
    /// them on the block it makes from `CRYSTALLINE_EMBEDDINGS_*`. A `bedrock`
    /// provider needs a model and one of [`BEDROCK_DIMENSIONS`], and
    /// `background_requests_per_minute` is never 0.
    pub fn check(&self) -> Result<(), String> {
        if self.provider.trim() == "bedrock" {
            if self.model.trim().is_empty() {
                return Err(
                    "embeddings.model must name a Bedrock model, for example us.cohere.embed-v4:0"
                        .to_string(),
                );
            }
            if let Some(d) = self.dimensions
                && !BEDROCK_DIMENSIONS.contains(&d)
            {
                return Err(format!(
                    "embeddings.dimensions must be 256, 512, 1024 or 1536 for the bedrock provider, got {d}"
                ));
            }
        }
        if self.background_requests_per_minute == Some(0) {
            return Err(
                "embeddings.background_requests_per_minute must be a positive whole number, got 0"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// Prompt routing configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PromptConfig {
    /// Path-glob to domain-filter rules, in order.
    #[serde(default)]
    pub rules: IndexMap<String, PromptRule>,
}

/// A single prompt routing rule: domain filters for a path glob.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PromptRule {
    /// Domains to include.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// Domains to exclude.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
}

/// Search ranking configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchConfig {
    /// The salience-prior weight for hybrid ranking. Absent uses the store
    /// default. The maximum lift a fully-salient engram receives; a hit found
    /// only by the semantic half gets a smaller share of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub salience_weight: Option<f64>,
    /// The ranking multiplier for engrams whose status is deprecated,
    /// superseded, archived or legacy. Absent uses the store default. A soft
    /// fade that reorders results and never filters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_weight: Option<f64>,
}

// --- per-domain config -------------------------------------------------------

/// The per-domain `.crystalline.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DomainConfig {
    /// Verify overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<VerifyConfig>,
}

/// Verify overrides for a domain.
///
/// Read through `RawVerifyConfig`, so one rule override whose value is not
/// a word (`E007: 1`, `E001: false`) is kept aside in `not_words` and
/// reported per rule, instead of failing the whole file and taking every
/// other override with it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawVerifyConfig")]
pub struct VerifyConfig {
    /// Rule id to severity overrides.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub rules: IndexMap<String, String>,
    /// Default per-file token budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<usize>,
    /// Named token budgets.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub token_budgets: IndexMap<String, usize>,
    /// Required file entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_files: Vec<RequiredFile>,
    /// The rules whose override value is not a word at all, in file order.
    /// They take no effect and are reported as `M108`; never written back.
    #[serde(skip)]
    pub not_words: Vec<String>,
}

/// What `.crystalline.yaml`'s `verify` block deserializes as before it
/// becomes a [`VerifyConfig`]: a rule value may be anything, and only a word
/// becomes an override.
#[derive(Deserialize)]
struct RawVerifyConfig {
    #[serde(default)]
    rules: IndexMap<String, RuleValue>,
    #[serde(default)]
    token_budget: Option<usize>,
    #[serde(default)]
    token_budgets: IndexMap<String, usize>,
    #[serde(default)]
    required_files: Vec<RequiredFile>,
}

/// One rule override's value: a word, or anything else (a number, a boolean,
/// a list), which is kept only as the fact that it was not a word.
#[derive(Deserialize)]
#[serde(untagged)]
enum RuleValue {
    Word(String),
    NotAWord(serde::de::IgnoredAny),
}

impl From<RawVerifyConfig> for VerifyConfig {
    fn from(raw: RawVerifyConfig) -> VerifyConfig {
        let mut rules = IndexMap::new();
        let mut not_words = Vec::new();
        for (rule, value) in raw.rules {
            match value {
                RuleValue::Word(word) => {
                    rules.insert(rule, word);
                }
                RuleValue::NotAWord(_) => not_words.push(rule),
            }
        }
        VerifyConfig {
            rules,
            token_budget: raw.token_budget,
            token_budgets: raw.token_budgets,
            required_files: raw.required_files,
            not_words,
        }
    }
}

/// A required file entry within a domain's verify config.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RequiredFile {
    /// The file path, relative to the domain root.
    pub path: String,
    /// Whether the file must carry frontmatter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_frontmatter: Option<bool>,
    /// Required section headings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_sections: Vec<String>,
    /// Per-section rules.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub sections: IndexMap<String, SectionRule>,
}

/// Rules for a named section in a required file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SectionRule {
    /// Minimum number of zero-indent bullets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_top_level_bullets: Option<usize>,
    /// A fallback section if this one is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_section: Option<String>,
    /// Maximum bullet length in characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bullet_length: Option<usize>,
}

// --- repo-local config -------------------------------------------------------

/// The repo-local `.crystalline.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoConfig {
    /// Domain ordering hint for prompt generation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preferred_domains: Vec<String>,
}

// --- IO ----------------------------------------------------------------------

/// Load and parse a YAML config file.
pub fn load_yaml<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source,
    })?;
    serde_yaml_ng::from_str(&text).map_err(|e| ConfigError::Yaml(e.to_string()))
}

/// Serialize and atomically save a config to a YAML file, through a symbolic
/// link when `path` is one ([`save_bytes_through_link`]).
pub fn save_yaml<T: Serialize>(path: &Path, value: &T) -> Result<(), ConfigError> {
    let yaml = serde_yaml_ng::to_string(value).map_err(|e| ConfigError::Yaml(e.to_string()))?;
    save_bytes_through_link(path, yaml.as_bytes())
}

/// [`save_bytes`] for a configuration file a person may keep elsewhere: when
/// `path` is a symbolic link (a dotfiles checkout), the file it points to is
/// written, so the link stays a link. The temporary file is made beside that
/// target and renamed over it, and on Unix it takes the target's mode first,
/// so a `config.yaml` kept owner only stays owner only. A link whose target
/// is missing creates the target.
pub fn save_bytes_through_link(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    save_bytes_through_link_in(path, bytes, write_fence::fence())
}

/// [`save_bytes_through_link`] under `fence`. The fence checks the link and
/// its target, so a link cannot carry a write into a folder it guards.
fn save_bytes_through_link_in(
    path: &Path,
    bytes: &[u8],
    fence: Option<&WriteFence>,
) -> Result<(), ConfigError> {
    if let Some(fence) = fence {
        fence.check(path)?;
    }
    let target = link_target(path).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source,
    })?;
    if let Some(fence) = fence {
        fence.check(&target)?;
    }
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    let io = |source| ConfigError::Io {
        path: target.display().to_string(),
        source,
    };
    let tmp = temp_sibling(&target);
    let written = std::fs::write(&tmp, bytes).and_then(|()| {
        #[cfg(unix)]
        if let Ok(meta) = std::fs::metadata(&target) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, &target)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(io)
}

/// The file `path` names once every symbolic link on its last component is
/// followed: `path` itself when it is no link or does not exist. A relative
/// link is read from the folder the link is in. The folders above are left
/// as they are spelled. Gives up after 40 links, as the kernel does.
fn link_target(path: &Path) -> std::io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let next = std::fs::read_link(&current)?;
                current = if next.is_absolute() {
                    next
                } else {
                    current.parent().unwrap_or(Path::new("")).join(next)
                };
            }
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(current),
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(format!(
        "{}: too many levels of symbolic links",
        path.display()
    )))
}

/// Atomically write raw bytes to a file: create the parent directory if it is
/// missing, write a sibling temporary file, then rename it into place. This is
/// the IO half of [`save_yaml`], extracted so a caller with an already-encoded
/// payload (JSON, for example) gets the same atomicity and directory-creation
/// guarantees without round-tripping through YAML.
pub fn save_bytes(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    save_bytes_in(path, bytes, write_fence::fence())
}

/// [`save_bytes`] under `fence`, the process's own one in production.
fn save_bytes_in(path: &Path, bytes: &[u8], fence: Option<&WriteFence>) -> Result<(), ConfigError> {
    // Before the parent folder is created: a new folder under AppData is
    // redirected inside a package just like a new file.
    if let Some(fence) = fence {
        fence.check(path)?;
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    write_atomic_in(path, bytes, fence).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source,
    })
}

/// Write `bytes` to `path` atomically: write a sibling temporary file, then
/// rename it into place, so a crash or a concurrent read mid-write never
/// observes a truncated file. `pub(crate)` since callers outside this module
/// (the importer's markdown write path, `crate::import`) are all within this
/// crate; each wraps the plain `io::Error` in its own error type, matching
/// `save_bytes` above. Does not create the parent directory - callers that
/// need one (like `save_bytes`) create it first.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_in(path, bytes, write_fence::fence())
}

/// [`write_atomic`] under `fence`.
fn write_atomic_in(path: &Path, bytes: &[u8], fence: Option<&WriteFence>) -> std::io::Result<()> {
    write_fence::check_io(fence, path)?;
    let tmp = temp_sibling(path);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Copy `src` to `dest` atomically: copy into a sibling temporary file next to
/// `dest`, then rename it into place. The copy half of the same crash-hygiene
/// pattern as [`write_atomic`], for a caller (the importer's verbatim
/// non-markdown copy path) that has a source file to duplicate rather than an
/// already-encoded payload in memory. Does not create the parent directory.
pub(crate) fn copy_atomic(src: &Path, dest: &Path) -> std::io::Result<()> {
    copy_atomic_in(src, dest, write_fence::fence())
}

/// [`copy_atomic`] under `fence`.
fn copy_atomic_in(src: &Path, dest: &Path, fence: Option<&WriteFence>) -> std::io::Result<()> {
    write_fence::check_io(fence, dest)?;
    let tmp = temp_sibling(dest);
    std::fs::copy(src, &tmp)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

fn temp_sibling(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".tmp.{}", std::process::id()));
    path.with_file_name(name)
}

/// Expand a leading `~` to the user's home directory.
pub fn expand_tilde(path: &str) -> PathBuf {
    match home_dir() {
        Ok(home) => expand_tilde_in(path, &home),
        Err(_) => PathBuf::from(path),
    }
}

/// [`expand_tilde`] against `home` rather than the user's own home, so a
/// caller (and a test) can compare paths under one home it names.
pub fn expand_tilde_in(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(path)
}

fn home_dir() -> Result<PathBuf, ConfigError> {
    etcetera::home_dir().map_err(|e| ConfigError::Home(e.to_string()))
}

/// The remediation text appended when macOS privacy protection is the likely
/// cause of an io error. Kept to one sentence so every surface (an MCP tool
/// error, the daemon log, the CLI) can carry it verbatim.
const MACOS_PRIVACY_HINT: &str = "macOS privacy protection is likely blocking access to this folder - allow it in System Settings > Privacy & Security > Files and Folders for the app that runs Crystalline (for example Claude or your terminal) or grant that app Full Disk Access, then restart it";

/// A suffix for io error displays when macOS privacy protection is the likely
/// cause: the error is EPERM (os error 1, what TCC denials return, unlike the
/// EACCES of plain permission bits) and the path sits in a protected user
/// folder (Documents, Desktop, Downloads). Empty otherwise, so display
/// attributes can append it unconditionally.
pub fn io_hint_suffix(path: &str, source: &std::io::Error) -> String {
    if cfg!(target_os = "macos")
        && source.raw_os_error() == Some(1)
        && let Ok(home) = home_dir()
        && in_protected_folder(path, &home)
    {
        return format!("; {MACOS_PRIVACY_HINT}");
    }
    String::new()
}

/// Whether `path` sits inside one of the user folders macOS privacy
/// protection guards (Documents, Desktop, Downloads in the user's home).
/// Always false on other platforms. Doctor uses it to say that new domains
/// would land in such a folder.
pub fn in_protected_user_folder(path: &Path) -> bool {
    cfg!(target_os = "macos")
        && home_dir().is_ok_and(|home| in_protected_folder(&path.to_string_lossy(), &home))
}

/// Whether `path` sits inside one of the user folders macOS privacy
/// protection guards. Component-wise prefix match, so `Documents-alt` never
/// matches.
fn in_protected_folder(path: &str, home: &std::path::Path) -> bool {
    let p = std::path::Path::new(path);
    ["Documents", "Desktop", "Downloads"]
        .iter()
        .any(|f| p.starts_with(home.join(f)))
}

// --- default paths -----------------------------------------------------------

const APP: &str = "crystalline";

fn base() -> Result<impl BaseStrategy, ConfigError> {
    etcetera::choose_base_strategy().map_err(|e| ConfigError::Home(e.to_string()))
}

/// Whether `path` lies in an app package's private store,
/// `...\Packages\<family>\LocalCache\Roaming`. Split on both separators, so
/// a Windows path reads the same on any machine a test runs on, and compared
/// without regard to ASCII case, as Windows compares paths.
pub fn names_package_local_cache(path: &Path) -> bool {
    let text = path.to_string_lossy().to_ascii_lowercase();
    let parts: Vec<&str> = text.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    parts
        .windows(4)
        .any(|w| w[0] == "packages" && w[2] == "localcache" && w[3] == "roaming")
}

/// The roaming root on Windows: `APPDATA` as it is, unless it names an app
/// package's private store, which is where Claude Desktop's package may
/// point it. Then, and when it is unset or empty, the known folder
/// (`known`), so the state folder and the pipe name derived from it match
/// the ones every process outside the package uses. `None` when neither
/// answers, and the caller falls back to etcetera.
pub fn roaming_root(
    appdata: Option<&std::ffi::OsStr>,
    known: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    match appdata.filter(|value| !value.is_empty()) {
        Some(value) if !names_package_local_cache(Path::new(value)) => Some(PathBuf::from(value)),
        _ => known(),
    }
}

/// Whether `path` lies anywhere in an app package's private store,
/// `...\Packages\<family>\LocalCache`, roaming or local. Read like
/// [`names_package_local_cache`].
pub fn names_package_store(path: &Path) -> bool {
    let text = path.to_string_lossy().to_ascii_lowercase();
    let parts: Vec<&str> = text.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    parts
        .windows(3)
        .any(|w| w[0] == "packages" && w[2] == "localcache")
}

/// The local AppData root, read like [`roaming_root`]: `LOCALAPPDATA` as it
/// is, unless it names an app package's private store, then (and when it is
/// unset or empty) the known folder. `None` when neither answers.
pub fn local_root(
    localappdata: Option<&std::ffi::OsStr>,
    known: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    match localappdata.filter(|value| !value.is_empty()) {
        Some(value) if !names_package_store(Path::new(value)) => Some(PathBuf::from(value)),
        _ => known(),
    }
}

/// This machine's real local AppData folder: [`local_root`] over
/// `LOCALAPPDATA` and, on Windows, `FOLDERID_LocalAppData`. Elsewhere only
/// the variable counts (a test sets it), and `None` without one.
pub fn local_appdata() -> Option<PathBuf> {
    #[cfg(windows)]
    let known = known_local_folder;
    #[cfg(not(windows))]
    let known = || None;
    local_root(std::env::var_os("LOCALAPPDATA").as_deref(), known)
}

/// `FOLDERID_RoamingAppData` from the shell, the call etcetera makes when
/// `APPDATA` is unset.
#[cfg(windows)]
fn known_roaming_folder() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData)
}

/// `FOLDERID_LocalAppData` from the shell.
#[cfg(windows)]
fn known_local_folder() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData)
}

/// A known folder's path from the shell, `None` when it does not answer.
#[cfg(windows)]
fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::S_OK;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath};
    let mut raw: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: a known folder id, no token (the current user) and an out
    // pointer the call fills with a string it allocates.
    let rc = unsafe {
        SHGetKnownFolderPath(
            id,
            KF_FLAG_DONT_VERIFY as u32,
            std::ptr::null_mut(),
            &mut raw,
        )
    };
    let path = (rc == S_OK && !raw.is_null()).then(|| {
        let mut len = 0usize;
        // SAFETY: the call returned a NUL-terminated wide string.
        while unsafe { *raw.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` wide chars before the NUL, all initialized.
        let wide = unsafe { std::slice::from_raw_parts(raw, len) };
        PathBuf::from(std::ffi::OsString::from_wide(wide))
    });
    // SAFETY: frees what the call allocated; a null pointer is a no-op.
    unsafe { CoTaskMemFree(raw.cast()) };
    path
}

/// The kinds of folder the test guard stands in for. Windows keeps the
/// config and the state in one roaming folder, so its stand-in is one too.
const CONFIG_KIND: &str = if cfg!(windows) { "roaming" } else { "config" };
const STATE_KIND: &str = if cfg!(windows) { "roaming" } else { "state" };

/// The application config directory, for example `~/.config/crystalline`.
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    #[cfg(windows)]
    if let Some(root) = roaming_root(std::env::var_os("APPDATA").as_deref(), known_roaming_folder) {
        return Ok(guarded(CONFIG_KIND, root.join(APP)));
    }
    Ok(guarded(CONFIG_KIND, base()?.config_dir().join(APP)))
}

/// The global config file path, `<config_dir>/config.yaml`.
pub fn global_config_path() -> Result<PathBuf, ConfigError> {
    Ok(config_dir()?.join("config.yaml"))
}

/// The application state directory, for example `~/.local/state/crystalline`.
/// Windows has no state directory, so it is the roaming folder, like the
/// config directory.
pub fn state_dir() -> Result<PathBuf, ConfigError> {
    #[cfg(windows)]
    if let Some(root) = roaming_root(std::env::var_os("APPDATA").as_deref(), known_roaming_folder) {
        return Ok(guarded(STATE_KIND, root.join(APP)));
    }
    let b = base()?;
    let root = b.state_dir().unwrap_or_else(|| b.data_dir());
    Ok(guarded(STATE_KIND, root.join(APP)))
}

/// `dir` as it is, except in a test binary, which is never given a folder of
/// the person running it (`test_guard`).
fn guarded(_kind: &str, dir: PathBuf) -> PathBuf {
    #[cfg(any(test, feature = "testing"))]
    let dir = test_guard::isolate(_kind, dir);
    dir
}

/// The derived index database path, `<state_dir>/index.db`.
pub fn index_db_path() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("index.db"))
}

/// The web API's users and sessions database, `<state_dir>/web-auth.db`.
///
/// Deliberately not derived from the index database path: credentials are not
/// knowledge, they must survive a `reindex --wipe` that discards the index,
/// and `--db` names a scratch index rather than a second set of accounts. The
/// `crystalline users` CLI and the daemon both resolve the file here, so the
/// two always meet on one path.
pub fn web_auth_db_path() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("web-auth.db"))
}

/// Where the accounts, sessions, MCP tokens and OAuth grants live: the
/// `web-auth.db` file in the state directory, or the configured Postgres
/// database and schema, beside the index.
#[derive(Clone, Debug)]
pub enum AccountsLocation {
    /// A Turso file, `<state_dir>/web-auth.db`.
    File(PathBuf),
    /// The Postgres database (and schema) the index uses.
    Postgres(DatabaseConfig),
}

impl AccountsLocation {
    /// The accounts location for `db`: Postgres when `db` names the postgres
    /// backend, else the `web-auth.db` file in `state_dir`, the same path
    /// [`web_auth_db_path`] gives for the default state directory.
    pub fn resolve(db: &DatabaseConfig, state_dir: &Path) -> AccountsLocation {
        match db.backend {
            DatabaseBackend::Postgres => AccountsLocation::Postgres(db.clone()),
            DatabaseBackend::Turso => AccountsLocation::File(state_dir.join("web-auth.db")),
        }
    }

    /// Whether accounts may already be stored here: the file exists, or the
    /// location is Postgres, where it always counts as present (the tables
    /// are created on the first open).
    pub fn exists(&self) -> bool {
        match self {
            AccountsLocation::File(path) => path.exists(),
            AccountsLocation::Postgres(_) => true,
        }
    }
}

/// The single-instance lock path, `<state_dir>/service.lock`. Lock only: the
/// owner holds an exclusive OS lock on this file for its lifetime and the
/// contents are meaningless. The owner's record lives at [`service_info_path`],
/// never in this file, because Windows region locks are mandatory: reading or
/// writing a locked file through any other handle fails there.
pub fn service_lock_path() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("service.lock"))
}

/// The daemon record path, `<state_dir>/service.json`: the owner's pid, socket
/// and version, written once the socket is bound and removed on shutdown. Kept
/// apart from `service.lock` so reading the record never touches the locked
/// file (see [`service_lock_path`]).
pub fn service_info_path() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("service.json"))
}

/// The service socket path, `<state_dir>/service.sock`.
pub fn service_sock_path() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("service.sock"))
}

/// The spawned daemon's stderr log, `<state_dir>/daemon.log`. A daemon spawned
/// by the MCP bridge is fully detached, so without this file a startup failure
/// is invisible; the log made the difference between a one-log field diagnosis
/// and a blind one.
pub fn daemon_log_path() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("daemon.log"))
}

/// The daemon's own scratch directory, `<state_dir>/tmp`. The daemon points the
/// process temp location here at startup so a database engine's sorter spill
/// lands somewhere identifiable and reclaimable instead of the user's shared
/// system temp directory, where a killed process leaves it behind forever.
/// Owned by the daemon: nothing else writes here, so it is the only directory
/// the startup sweep is ever allowed to delete from.
pub fn temp_store_dir() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("tmp"))
}

/// The directory holding every origin's on-disk state, `<state_dir>/origins`.
pub fn origins_state_dir() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("origins"))
}

/// One domain's origin state directory, `<state_dir>/origins/<domain>`. Holds
/// the origin state file, the base snapshot and any recorded conflicts.
pub fn origin_state_dir(domain: &str) -> Result<PathBuf, ConfigError> {
    Ok(origins_state_dir()?.join(domain))
}

/// The instance-id path, `<state_dir>/instance-id`. Holds this machine and
/// state-directory's stable identity for shared-database collaboration.
pub fn instance_id_path() -> Result<PathBuf, ConfigError> {
    Ok(state_dir()?.join("instance-id"))
}

/// Read this instance's stable id, generating and persisting a fresh UUID v4 on
/// first use. The id lives at `<state_dir>/instance-id` and is stable across
/// restarts, so a shared-database deployment can tell one worker from another
/// (host locks, ownership surfacing). Two state directories on one machine (two
/// isolated `HOME`s) get two ids, exactly the isolation multi-instance testing
/// needs.
pub fn read_or_create_instance_id() -> Result<String, ConfigError> {
    let path = instance_id_path()?;
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    // Inside an app package a new file here would land in the package's
    // private copy: refused like every other write under AppData.
    write_fence::check_write(&path)?;
    let id = uuid::Uuid::new_v4().to_string();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }
    std::fs::write(&path, id.as_bytes()).map_err(|source| ConfigError::Io {
        path: path.display().to_string(),
        source,
    })?;
    Ok(id)
}

/// The application cache directory, for example `~/.cache/crystalline`.
pub fn cache_dir() -> Result<PathBuf, ConfigError> {
    Ok(base()?.cache_dir().join(APP))
}

/// The environment variable that overrides `models_dir()`. Container images
/// that bake the embedding model in set this to a non-volume path so the
/// baked files are never shadowed by a bind mount over the cache directory.
const MODELS_DIR_ENV: &str = "CRYSTALLINE_MODELS_DIR";

/// The embedding model cache directory. `<cache_dir>/models` by default, or
/// the value of `CRYSTALLINE_MODELS_DIR` when that variable is set to a
/// non-empty value (a leading `~` is expanded via `expand_tilde`). An unset
/// or empty variable falls back to the default.
pub fn models_dir() -> Result<PathBuf, ConfigError> {
    if let Ok(dir) = std::env::var(MODELS_DIR_ENV)
        && !dir.is_empty()
    {
        return Ok(expand_tilde(&dir));
    }
    Ok(cache_dir()?.join("models"))
}

/// True when `CRYSTALLINE_MODELS_DIR` names the model cache, so the folder is
/// the user's rather than the default one Crystalline manages under its cache
/// directory. Nothing is ever removed from the model's own snapshots in a
/// folder the user provides.
pub fn models_dir_is_user_provided() -> bool {
    std::env::var(MODELS_DIR_ENV).is_ok_and(|dir| !dir.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth_config(mcp: Option<bool>, oauth: Option<bool>, http: Option<&str>) -> GlobalConfig {
        GlobalConfig {
            auth: Some(AuthConfig {
                mcp,
                oauth,
                ..AuthConfig::default()
            }),
            service: http.map(|a| ServiceConfig {
                http: Some(HttpSetting::Address(a.to_string())),
                ..ServiceConfig::default()
            }),
            ..GlobalConfig::default()
        }
    }

    /// An unset `auth.mcp` is on where other machines can reach the HTTP
    /// endpoint: any address that is not loopback, a name included, and a
    /// bind to every interface.
    #[test]
    fn an_unset_auth_mcp_is_on_for_a_reachable_bind() {
        for addr in [
            "0.0.0.0:7411",
            "[::]:7411",
            "192.168.1.20:7411",
            "muthur.lan:7411",
        ] {
            let mcp = McpAuth::resolve(None, Some(addr));
            assert!(mcp.on, "{addr}");
            assert!(!mcp.explicit, "{addr}");
            assert!(mcp.listens_on_network(), "{addr}");
            assert_eq!(mcp.source(), "default");
            assert_eq!(mcp.display(), format!("on (default, listens on {addr})"));
        }
        // The configured address gives the same answer to a caller with no daemon.
        let config = auth_config(None, None, Some("0.0.0.0:7411"));
        assert!(config.auth_mcp_configured().on);
        assert_eq!(config.configured_http().as_deref(), Some("0.0.0.0:7411"));
        // An explicit value always wins.
        let on = McpAuth::resolve(Some(true), Some("0.0.0.0:7411"));
        assert!(on.on && on.explicit);
        assert_eq!(on.source(), "config");
        assert_eq!(on.display(), "on (set)");
    }

    /// Loopback, and a daemon with no HTTP endpoint at all, have no network
    /// door: an unset `auth.mcp` stays off there.
    #[test]
    fn an_unset_auth_mcp_is_off_on_loopback() {
        for addr in [
            "127.0.0.1:7411",
            "127.0.0.2:7411",
            "[::1]:7411",
            "localhost:7411",
        ] {
            let mcp = McpAuth::resolve(None, Some(addr));
            assert!(!mcp.on, "{addr}");
            assert!(!mcp.listens_on_network(), "{addr}");
            assert_eq!(mcp.display(), "off (default, loopback)");
        }
        let none = McpAuth::resolve(None, None);
        assert!(!none.on);
        assert!(!none.listens_on_network());
        assert_eq!(none.display(), "off (default, no HTTP endpoint)");
        // Nothing configured binds the loopback default.
        let config = GlobalConfig::default();
        assert_eq!(config.configured_http().as_deref(), Some(DEFAULT_HTTP_ADDR));
        assert!(!config.auth_mcp_configured().on);
        let closed = GlobalConfig {
            service: Some(ServiceConfig {
                http: Some(HttpSetting::Enabled(false)),
                ..ServiceConfig::default()
            }),
            ..GlobalConfig::default()
        };
        assert_eq!(closed.configured_http(), None);
        assert!(!closed.auth_mcp_configured().on);
        // An explicit false on a reachable bind is the open tier, as asked.
        let off = McpAuth::resolve(Some(false), Some("0.0.0.0:7411"));
        assert!(!off.on && off.explicit && off.listens_on_network());
        assert_eq!(off.display(), "off (set)");
    }

    /// A loopback bind behind a reverse proxy that `service.public_url` names
    /// on another machine is reachable: an unset `auth.mcp` is on there, and
    /// only the host is shown. A loopback public URL changes nothing, and an
    /// explicit false still wins.
    #[test]
    fn a_public_url_on_another_host_counts_as_reachable() {
        let url = Some("https://kb.example.com/team/");
        let mcp = McpAuth::resolve_published(None, Some("127.0.0.1:7411"), url);
        assert!(mcp.on && !mcp.explicit && mcp.reachable());
        assert!(!mcp.listens_on_network());
        assert_eq!(mcp.published.as_deref(), Some("kb.example.com"));
        assert_eq!(mcp.display(), "on (default, public URL kb.example.com)");
        assert_eq!(mcp.display_without_addresses(), "on (default, public URL)");
        assert_eq!(
            McpAuth::resolve(None, Some("0.0.0.0:7411")).display_without_addresses(),
            "on (default, listens on the network)"
        );
        let config = GlobalConfig {
            service: Some(ServiceConfig {
                public_url: Some("https://kb.example.com".to_string()),
                ..ServiceConfig::default()
            }),
            ..GlobalConfig::default()
        };
        assert!(config.auth_mcp_configured().on);
        assert!(config.auth_oauth_configured());
        let off = McpAuth::resolve_published(Some(false), Some("127.0.0.1:7411"), url);
        assert!(!off.on && off.reachable());
        assert_eq!(off.display(), "off (set)");
        // No HTTP endpoint: nothing for a proxy to forward to.
        assert!(!McpAuth::resolve_published(None, None, url).on);
    }

    #[test]
    fn a_loopback_public_url_leaves_auth_mcp_off() {
        for url in [
            "http://localhost:7411",
            "http://127.0.0.1:7411/",
            "http://[::1]:7411",
            "not a url",
        ] {
            let mcp = McpAuth::resolve_published(None, Some("127.0.0.1:7411"), Some(url));
            assert!(!mcp.on, "{url}");
            assert_eq!(mcp.published, None, "{url}");
            assert_eq!(mcp.display(), "off (default, loopback)", "{url}");
        }
        assert!(bind_is_loopback("[::ffff:127.0.0.1]:7411"));
    }

    /// `auth.oauth` unset follows the effective `auth.mcp`, derived from the
    /// bind, where the UI is served; an explicit value wins.
    #[test]
    fn oauth_follows_the_derived_value() {
        let config = auth_config(None, None, None);
        assert!(McpAuth::resolve(None, Some("0.0.0.0:7411")).oauth(&config));
        assert!(!McpAuth::resolve(None, Some("127.0.0.1:7411")).oauth(&config));
        let reachable = auth_config(None, None, Some("0.0.0.0:7411"));
        assert!(reachable.auth_oauth_configured());
        assert!(!auth_config(None, None, None).auth_oauth_configured());
        let no_oauth = auth_config(None, Some(false), None);
        assert!(!McpAuth::resolve(None, Some("0.0.0.0:7411")).oauth(&no_oauth));
        let no_ui = GlobalConfig {
            service: Some(ServiceConfig {
                ui: Some(false),
                ..ServiceConfig::default()
            }),
            ..GlobalConfig::default()
        };
        assert!(!McpAuth::resolve(None, Some("0.0.0.0:7411")).oauth(&no_ui));
    }

    /// Turso keeps the accounts in `web-auth.db` in the state directory;
    /// Postgres keeps them in the configured database, which always exists.
    #[test]
    fn accounts_location_follows_the_backend() {
        let dir = tempfile::tempdir().unwrap();
        let file = AccountsLocation::resolve(&DatabaseConfig::default(), dir.path());
        match &file {
            AccountsLocation::File(path) => assert_eq!(path, &dir.path().join("web-auth.db")),
            other => panic!("{other:?}"),
        }
        assert!(!file.exists());
        std::fs::write(dir.path().join("web-auth.db"), b"").unwrap();
        assert!(file.exists());
        let pg = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://u:secret@h/db".to_string()),
            schema: Some("team_a".to_string()),
            ..Default::default()
        };
        let loc = AccountsLocation::resolve(&pg, dir.path());
        match &loc {
            AccountsLocation::Postgres(cfg) => assert_eq!(cfg.schema.as_deref(), Some("team_a")),
            other => panic!("{other:?}"),
        }
        assert!(loc.exists());
        assert!(!format!("{loc:?}").contains("secret"));
    }

    #[test]
    fn the_webhook_debug_render_masks_the_secret_and_keeps_the_url() {
        let cfg = GlobalConfig {
            automation: Some(AutomationConfig {
                webhook: Some(WebhookConfig {
                    url: Some("https://hooks.example.com/a".into()),
                    secret: Some("hunter2".into()),
                }),
                evolve_threshold: None,
            }),
            ..GlobalConfig::default()
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(rendered.contains(SECRET_DISPLAY), "{rendered}");
        assert!(rendered.contains("hooks.example.com"), "{rendered}");
        assert_eq!(cfg.automation_evolve_threshold(), DEFAULT_EVOLVE_THRESHOLD);
    }

    /// The one place a config's own `Debug` is load bearing: the client
    /// secret is masked, the rest of the block is not, and the whole config
    /// inherits the mask because the derived impls above it delegate here.
    #[test]
    fn the_oidc_debug_render_masks_the_client_secret_and_nothing_else() {
        let cfg = GlobalConfig {
            auth: Some(AuthConfig {
                oidc: Some(OidcConfig {
                    issuer: Some("https://login.example.com/v2.0".into()),
                    client_id: Some("app-1234".into()),
                    client_secret: Some("hunter2".into()),
                    ..OidcConfig::default()
                }),
                ..AuthConfig::default()
            }),
            ..GlobalConfig::default()
        };

        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(rendered.contains(SECRET_DISPLAY), "{rendered}");
        assert!(rendered.contains("app-1234"), "{rendered}");
        assert!(rendered.contains("login.example.com"), "{rendered}");

        let unset = format!("{:?}", OidcConfig::default());
        assert!(unset.contains("client_secret: None"), "{unset}");
    }

    /// The other credential a config carries in a field that is not called
    /// one: a Postgres URL holds the database password inside it.
    #[test]
    fn the_database_debug_render_masks_the_url_and_keeps_the_backend() {
        let cfg = GlobalConfig {
            database: Some(DatabaseConfig {
                backend: DatabaseBackend::Postgres,
                url: Some("postgres://crystalline:hunter2@db.example.test/crystalline".into()),
                schema: None,
                ..Default::default()
            }),
            ..GlobalConfig::default()
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(!rendered.contains("db.example.test"), "{rendered}");
        assert!(rendered.contains(SECRET_DISPLAY), "{rendered}");
        assert!(rendered.contains("Postgres"), "{rendered}");

        let unset = format!("{:?}", DatabaseConfig::default());
        assert!(unset.contains("url: None"), "{unset}");
    }

    #[test]
    fn github_stacks_defaults_true_and_reads_the_key() {
        let mut config = GlobalConfig::default();
        assert!(
            config.github_stacks(),
            "absent github block means stacks allowed"
        );
        config.github = Some(GitHubConfig {
            stacks: Some(false),
            ..Default::default()
        });
        assert!(!config.github_stacks());
        config.github = Some(GitHubConfig {
            stacks: Some(true),
            ..Default::default()
        });
        assert!(config.github_stacks());
    }

    /// Absent says nothing, so the mode follows the App
    /// ([`EffectiveShareIdentity`]), and only the exact word `personal` selects
    /// the split. Anything else - a
    /// typo, or a spelling from a newer build - reads as `Instance`: a config
    /// file is hand-edited, so a mistyped value must not silently move an
    /// instance into or out of the stricter mode. The settings registry is
    /// what refuses a bad value on the way in.
    #[test]
    fn github_share_identity_setting_reads_the_key_and_tolerates_a_typo() {
        let mut config = GlobalConfig::default();
        assert_eq!(
            config.github_share_identity_setting(),
            None,
            "an absent github block says nothing"
        );
        config.github = Some(GitHubConfig::default());
        assert_eq!(config.github_share_identity_setting(), None);

        config.github = Some(GitHubConfig {
            share_identity: Some("personal".to_string()),
            ..Default::default()
        });
        assert_eq!(
            config.github_share_identity_setting(),
            Some(ShareIdentityMode::Personal)
        );

        config.github = Some(GitHubConfig {
            share_identity: Some("instance".to_string()),
            ..Default::default()
        });
        assert_eq!(
            config.github_share_identity_setting(),
            Some(ShareIdentityMode::Instance)
        );

        for garbage in ["sideways", "Personal", "", "  ", "personnel"] {
            config.github = Some(GitHubConfig {
                share_identity: Some(garbage.to_string()),
                ..Default::default()
            });
            assert_eq!(
                config.github_share_identity_setting(),
                Some(ShareIdentityMode::Instance),
                "'{garbage}' must read as instance and never follow the App"
            );
        }
    }

    /// The rule itself: an explicit key wins whatever the App, an absent key
    /// follows the App, and an App not read yet keeps the narrower mode.
    #[test]
    fn the_effective_share_identity_follows_the_key_then_the_app() {
        use GithubAppPresence as App;
        use ShareIdentityMode::{Instance, Personal};
        for app in [App::None, App::Configured, App::Loading] {
            for mode in [Instance, Personal] {
                let effective = EffectiveShareIdentity::resolve(Some(mode), app);
                assert_eq!(effective.mode, mode, "{app:?}");
                assert!(!effective.is_default());
            }
        }
        for (app, mode, reason) in [
            (App::None, Instance, ShareIdentityReason::NoApp),
            (App::Configured, Personal, ShareIdentityReason::App),
            (App::Loading, Instance, ShareIdentityReason::AppLoading),
        ] {
            let effective = EffectiveShareIdentity::resolve(None, app);
            assert_eq!((effective.mode, effective.reason), (mode, reason));
            assert!(effective.is_default());
        }
        assert_eq!(
            EffectiveShareIdentity::resolve(None, App::Configured).reason_text(),
            "default, because a GitHub App is configured"
        );
    }

    /// The configured agent account is trimmed, and an empty or blank value is
    /// the same as an absent one: unset means an HTTP-MCP share has no identity
    /// to run under and is refused rather than falling back to the instance.
    #[test]
    fn github_agent_identity_reads_the_key_and_treats_empty_as_unset() {
        let mut config = GlobalConfig::default();
        assert_eq!(config.github_agent_identity(), None);

        config.github = Some(GitHubConfig {
            agent_identity: Some("share-bot".to_string()),
            ..Default::default()
        });
        assert_eq!(config.github_agent_identity(), Some("share-bot"));

        config.github = Some(GitHubConfig {
            agent_identity: Some("  share-bot  ".to_string()),
            ..Default::default()
        });
        assert_eq!(config.github_agent_identity(), Some("share-bot"));

        for blank in ["", "   "] {
            config.github = Some(GitHubConfig {
                agent_identity: Some(blank.to_string()),
                ..Default::default()
            });
            assert_eq!(config.github_agent_identity(), None);
        }
    }

    /// The two share-identity keys are absent from a config that never set
    /// them, so an install that never heard of personal mode round-trips to
    /// exactly the pre-feature yaml.
    #[test]
    fn share_identity_keys_do_not_serialize_when_unset() {
        let config = GlobalConfig {
            github: Some(GitHubConfig {
                enabled: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let yaml = serde_yaml_ng::to_string(&config).unwrap();
        assert!(!yaml.contains("share_identity"), "{yaml}");
        assert!(!yaml.contains("agent_identity"), "{yaml}");
    }

    #[test]
    fn override_reads_on_off_auto_and_booleans() {
        use crate::harness::{HarnessKind, SkillDeliveryOverride as O};
        let config: GlobalConfig = serde_yaml_ng::from_str(
            "skills:\n  serve: false\n  mcp:\n    claude-code: off\n    cursor: true\n    unknown-harness: on\n",
        )
        .unwrap();
        assert_eq!(
            config.skill_delivery_override(HarnessKind::ClaudeCode),
            O::Off
        );
        assert_eq!(config.skill_delivery_override(HarnessKind::Cursor), O::On);
        assert_eq!(config.skill_delivery_override(HarnessKind::Codex), O::Auto);
        assert_eq!(config.skills_serve(), SkillsServe::Never);
        let yaml = serde_yaml_ng::to_string(&config).unwrap();
        let again: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(again, config, "{yaml}");
        assert_eq!(
            GlobalConfig::default().skill_delivery_override(HarnessKind::ClaudeCode),
            O::Auto
        );
        assert!(
            serde_yaml_ng::from_str::<GlobalConfig>("skills:\n  mcp:\n    codex: sometimes\n")
                .is_err()
        );
    }

    /// The tri-state parses from every spelling it can arrive in, and the two
    /// booleans survive a round trip as booleans, so an existing config that
    /// set `skills.serve` before the setting grew its third value is neither
    /// rejected nor silently rewritten.
    #[test]
    fn skills_serve_accepts_booleans_and_auto_in_both_directions() {
        for (yaml, expected) in [
            ("skills:\n  serve: false\n", SkillsServe::Never),
            ("skills:\n  serve: true\n", SkillsServe::Always),
            ("skills:\n  serve: auto\n", SkillsServe::Auto),
            ("skills:\n  serve: \"true\"\n", SkillsServe::Always),
            ("skills:\n  serve: \"false\"\n", SkillsServe::Never),
        ] {
            let config: GlobalConfig = serde_yaml_ng::from_str(yaml).unwrap();
            assert_eq!(config.skills_serve(), expected, "parsing {yaml:?}");
        }

        assert_eq!(
            GlobalConfig::default().skills_serve(),
            SkillsServe::Auto,
            "an absent block decides per connection"
        );
        assert_eq!(
            serde_yaml_ng::from_str::<GlobalConfig>("skills: {}\n")
                .unwrap()
                .skills_serve(),
            SkillsServe::Auto,
            "an absent key decides per connection"
        );
        assert!(
            serde_yaml_ng::from_str::<GlobalConfig>("skills:\n  serve: sometimes\n").is_err(),
            "an unknown value is rejected rather than silently defaulted"
        );

        // Booleans serialize back as booleans, only auto as a string.
        for (value, expected) in [
            (SkillsServe::Never, "serve: false"),
            (SkillsServe::Always, "serve: true"),
            (SkillsServe::Auto, "serve: auto"),
        ] {
            let config = GlobalConfig {
                skills: Some(SkillsConfig {
                    serve: Some(value),
                    mcp: None,
                }),
                ..GlobalConfig::default()
            };
            let yaml = serde_yaml_ng::to_string(&config).unwrap();
            assert!(
                yaml.contains(expected),
                "{value:?} renders as {expected}:\n{yaml}"
            );
        }
    }

    /// The two HTTP-surface toggles default to on, `service.api = false` takes
    /// the UI down with it (a UI whose API is gone can only render a login
    /// error), and neither key is written back into a config that never set it.
    #[test]
    fn ui_and_api_default_to_on_and_the_api_toggle_carries_the_ui() {
        let empty = GlobalConfig::default();
        assert!(empty.ui_enabled(), "an absent config serves the UI");
        assert!(empty.api_enabled(), "an absent config serves the API");

        let absent_keys: GlobalConfig = serde_yaml_ng::from_str("service: {}\n").unwrap();
        assert!(absent_keys.ui_enabled(), "an absent key serves the UI");
        assert!(absent_keys.api_enabled(), "an absent key serves the API");

        let ui_off: GlobalConfig = serde_yaml_ng::from_str("service:\n  ui: false\n").unwrap();
        assert!(!ui_off.ui_enabled());
        assert!(ui_off.api_enabled(), "the UI toggle leaves the API alone");

        let api_off: GlobalConfig = serde_yaml_ng::from_str("service:\n  api: false\n").unwrap();
        assert!(!api_off.api_enabled());
        assert!(
            !api_off.ui_enabled(),
            "the API toggle takes the UI down with it"
        );

        let both_on: GlobalConfig =
            serde_yaml_ng::from_str("service:\n  ui: true\n  api: true\n").unwrap();
        assert!(both_on.ui_enabled());
        assert!(both_on.api_enabled());
    }

    /// The address people open the web UI at is read trimmed, and every
    /// spelling of "nothing was written here" answers `None`: an absent
    /// `service` block, an absent key, an empty string and a string of blanks
    /// all mean the address is derived per caller instead.
    #[test]
    fn the_instance_name_is_the_public_url_host_else_the_hostname() {
        let with = |value: &str| GlobalConfig {
            service: Some(ServiceConfig {
                public_url: Some(value.to_string()),
                ..ServiceConfig::default()
            }),
            ..GlobalConfig::default()
        };
        assert_eq!(
            with("https://crystalline.example.org/fluid").instance_name(),
            Some("crystalline.example.org".to_string())
        );
        assert_eq!(
            with("http://10.0.0.5:7411").instance_name(),
            Some("10.0.0.5:7411".to_string())
        );
        assert_eq!(
            with("https://crystalline.example.org:443/").instance_name(),
            Some("crystalline.example.org".to_string())
        );
        let hostname = whoami::hostname().ok().map(|h| {
            let h = h.trim();
            h.strip_suffix(".local").unwrap_or(h).to_string()
        });
        assert_eq!(
            GlobalConfig::default().instance_name(),
            hostname.filter(|h| !h.is_empty())
        );
        assert_eq!(
            with("  ").instance_name(),
            GlobalConfig::default().instance_name()
        );
    }

    #[test]
    fn service_public_url_is_none_when_unset_or_blank() {
        assert_eq!(GlobalConfig::default().service_public_url(), None);

        let absent_key: GlobalConfig = serde_yaml_ng::from_str("service: {}\n").unwrap();
        assert_eq!(absent_key.service_public_url(), None);

        let with = |value: &str| GlobalConfig {
            service: Some(ServiceConfig {
                public_url: Some(value.to_string()),
                ..ServiceConfig::default()
            }),
            ..GlobalConfig::default()
        };
        assert_eq!(with("").service_public_url(), None);
        assert_eq!(with("  ").service_public_url(), None);
        assert_eq!(
            with(" https://kb.example.com ").service_public_url(),
            Some("https://kb.example.com"),
            "a value written with stray blanks is read as the address it names"
        );
    }

    #[test]
    fn ui_and_api_round_trip_and_stay_absent_when_unset() {
        // An explicit false survives a round trip through the yaml.
        let off: GlobalConfig =
            serde_yaml_ng::from_str("service:\n  ui: false\n  api: false\n").unwrap();
        let yaml = serde_yaml_ng::to_string(&off).unwrap();
        assert!(yaml.contains("ui: false"), "{yaml}");
        assert!(yaml.contains("api: false"), "{yaml}");
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, off);

        // Unset fields never appear, so a config written before the keys
        // existed round-trips unchanged.
        let read_only_only: GlobalConfig =
            serde_yaml_ng::from_str("service:\n  read_only: true\n").unwrap();
        let yaml = serde_yaml_ng::to_string(&read_only_only).unwrap();
        assert!(!yaml.contains("ui:"), "{yaml}");
        assert!(!yaml.contains("api:"), "{yaml}");
    }

    #[test]
    fn protected_folder_detection_is_prefix_scoped() {
        let home = Path::new("/Users/u");
        assert!(in_protected_folder(
            "/Users/u/Documents/Crystalline/x.md",
            home
        ));
        assert!(in_protected_folder("/Users/u/Desktop/a", home));
        assert!(in_protected_folder("/Users/u/Downloads/b", home));
        assert!(!in_protected_folder("/Users/u/Projects/x.md", home));
        assert!(!in_protected_folder("/Users/u/Documents-alt/x.md", home));
        assert!(!in_protected_folder("/tmp/Documents/x.md", home));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn eperm_under_documents_earns_the_privacy_hint() {
        let docs = crate::config::expand_tilde("~/Documents/Crystalline/kb/x.md");
        let path = docs.to_string_lossy();
        let eperm = std::io::Error::from_raw_os_error(1);
        let suffix = io_hint_suffix(&path, &eperm);
        assert!(
            suffix.contains("Files and Folders"),
            "hint expected: {suffix}"
        );
        // EACCES is a plain permission problem, not privacy protection.
        let eacces = std::io::Error::from_raw_os_error(13);
        assert_eq!(io_hint_suffix(&path, &eacces), "");
        // EPERM outside a protected folder gets no hint.
        assert_eq!(io_hint_suffix("/tmp/x.md", &eperm), "");
    }

    #[test]
    fn database_absent_defaults_to_turso() {
        let cfg: GlobalConfig = serde_yaml_ng::from_str("domains: {}").unwrap();
        assert!(cfg.database.is_none());
        let effective = cfg.database();
        assert_eq!(effective.backend, DatabaseBackend::Turso);
        assert_eq!(effective.url, None);
        assert!(effective.validate().is_ok());
    }

    #[test]
    fn database_block_parses_postgres_with_url() {
        let yaml = "database:\n  backend: postgres\n  url: postgres://u:p@db:5432/crystalline\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(yaml).unwrap();
        let db = cfg.database.expect("database block");
        assert_eq!(db.backend, DatabaseBackend::Postgres);
        assert_eq!(
            db.url.as_deref(),
            Some("postgres://u:p@db:5432/crystalline")
        );
        assert!(db.validate().is_ok());
    }

    #[test]
    fn turso_default_round_trips_without_a_database_key() {
        // An absent database block must never write a `database:` line, so old
        // configs stay byte-identical.
        let cfg = GlobalConfig::default();
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("database"),
            "default config should not serialize a database block: {yaml}"
        );
    }

    #[test]
    fn database_backend_serializes_lowercase() {
        let cfg = GlobalConfig {
            database: Some(DatabaseConfig {
                backend: DatabaseBackend::Postgres,
                url: Some("postgresql://localhost/db".to_string()),
                schema: None,
                ..Default::default()
            }),
            ..GlobalConfig::default()
        };
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("backend: postgres"), "{yaml}");
        assert!(yaml.contains("url: postgresql://localhost/db"), "{yaml}");
    }

    #[test]
    fn database_schema_validates_identifiers() {
        for ok in ["team_a", "_x1", "a", &"a".repeat(63)] {
            assert!(validate_schema_name(ok).is_ok(), "{ok}");
        }
        for bad in ["Team", "1a", "a-b", "", &"a".repeat(64), "a b", "ä"] {
            assert!(validate_schema_name(bad).is_err(), "{bad}");
        }
        let db = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://localhost/db".to_string()),
            schema: Some("Team".to_string()),
            ..Default::default()
        };
        assert!(db.validate().is_err());
    }

    /// On Turso the schema changes nothing it did in 0.32: an unset one is
    /// never written, a 0.32 config with a Turso block reads and validates
    /// as before, and a stray schema there, even one that is no identifier,
    /// is never checked because nothing reads it.
    #[test]
    fn an_unset_schema_on_turso_changes_nothing() {
        let yaml = "database:\n  backend: turso\n  url: /tmp/custom-index.db\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(yaml).unwrap();
        let db = cfg.database.clone().unwrap();
        assert_eq!(db.schema, None);
        assert!(db.validate().is_ok());
        let written = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!written.contains("schema"), "{written}");
        assert!(GlobalConfig::default().database().validate().is_ok());
        let stray = DatabaseConfig {
            schema: Some("Not-An-Identifier".to_string()),
            ..db
        };
        assert!(stray.validate().is_ok());
    }

    #[test]
    fn database_config_debug_shows_schema_and_masks_url() {
        let db = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://u:hunter2@db/x".to_string()),
            schema: Some("team_a".to_string()),
            ..Default::default()
        };
        let rendered = format!("{db:?}");
        assert!(rendered.contains("team_a"), "{rendered}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(rendered.contains(SECRET_DISPLAY), "{rendered}");
    }

    /// The IAM keys are never written when unset, so a config with a
    /// database block reads and writes as before.
    #[test]
    fn unset_iam_keys_are_not_written() {
        let yaml = "database:\n  backend: postgres\n  url: postgres://u@h/db\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(yaml).unwrap();
        let db = cfg.database.clone().unwrap();
        assert_eq!(
            (db.iam_auth, db.iam_region.clone(), db.iam_host.clone()),
            (None, None, None)
        );
        let written = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!written.contains("iam"), "{written}");
        let set = "database:\n  backend: postgres\n  url: postgres://u@h/db\n  iam_auth: true\n  iam_region: eu-central-1\n  iam_host: kb.abc.eu-central-1.rds.amazonaws.com\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(set).unwrap();
        let db = cfg.database.unwrap();
        assert_eq!(db.iam_auth, Some(true));
        assert_eq!(db.iam_region.as_deref(), Some("eu-central-1"));
        assert!(db.validate().is_ok());
    }

    #[test]
    fn iam_auth_needs_the_postgres_backend() {
        let db = DatabaseConfig {
            iam_auth: Some(true),
            ..Default::default()
        };
        let err = db.validate().unwrap_err().to_string();
        assert!(err.contains("iam_auth needs the postgres backend"), "{err}");
        let off = DatabaseConfig {
            iam_auth: Some(false),
            ..Default::default()
        };
        assert!(off.validate().is_ok());
    }

    #[test]
    fn iam_host_is_a_host_with_an_optional_port() {
        for (ok, host, port) in [
            (
                "kb.abc.us-east-1.rds.amazonaws.com",
                "kb.abc.us-east-1.rds.amazonaws.com",
                None,
            ),
            ("kb.example:6543", "kb.example", Some(6543)),
            ("10.0.0.5", "10.0.0.5", None),
            ("10.0.0.5:5432", "10.0.0.5", Some(5432)),
            ("[2001:db8::1]", "[2001:db8::1]", None),
            ("[::1]:15432", "[::1]", Some(15432)),
            ("kb.example.", "kb.example.", None),
        ] {
            assert_eq!(split_iam_host(ok), Some((host, port)), "{ok}");
            assert!(validate_iam_host(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            ":5432",
            "kb.example:",
            "kb.example:0",
            "kb.example:65536",
            "kb.example:54x",
            "https://kb.example",
            "user@kb.example",
            "kb.example/db",
            "kb example",
            "::1",
            "[::1",
            "[not-an-ip]",
            "[::1]5432",
            "1.2.3.4.5",
            "256.0.0.1",
        ] {
            assert!(validate_iam_host(bad).is_err(), "{bad}");
        }
        let db = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://u@h/db".to_string()),
            iam_host: Some("https://kb.example".to_string()),
            ..Default::default()
        };
        assert!(db.validate().is_err());
    }

    #[test]
    fn database_config_debug_shows_the_iam_keys() {
        let db = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("postgres://u@db/x".to_string()),
            iam_auth: Some(true),
            iam_region: Some("eu-central-1".to_string()),
            iam_host: Some("kb.example:6543".to_string()),
            ..Default::default()
        };
        let rendered = format!("{db:?}");
        for part in ["iam_auth: Some(true)", "eu-central-1", "kb.example:6543"] {
            assert!(rendered.contains(part), "{rendered}");
        }
    }

    #[test]
    fn turso_url_is_an_optional_path_override_and_always_valid() {
        let db = DatabaseConfig {
            backend: DatabaseBackend::Turso,
            url: Some("/tmp/custom-index.db".to_string()),
            schema: None,
            ..Default::default()
        };
        assert!(db.validate().is_ok());
    }

    #[test]
    fn postgres_without_url_fails_validation() {
        let db = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: None,
            schema: None,
            ..Default::default()
        };
        assert!(db.validate().is_err());
    }

    #[test]
    fn postgres_with_a_non_postgres_url_fails_validation() {
        let db = DatabaseConfig {
            backend: DatabaseBackend::Postgres,
            url: Some("mysql://localhost/db".to_string()),
            schema: None,
            ..Default::default()
        };
        assert!(db.validate().is_err());
    }

    #[test]
    fn file_domain_entry_round_trips_without_a_kind_line() {
        // A file domain must serialize only its path, no `kind:`, so old
        // configs stay byte-identical.
        let mut domains = IndexMap::new();
        domains.insert("eng".to_string(), DomainEntry::file("/knowledge/eng"));
        let cfg = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !yaml.contains("kind"),
            "no kind line for a file domain: {yaml}"
        );
        assert!(yaml.contains("path: /knowledge/eng"), "{yaml}");
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn virtual_domain_entry_serializes_kind_and_no_path() {
        let mut domains = IndexMap::new();
        domains.insert("notes".to_string(), DomainEntry::virtual_domain());
        let cfg = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("kind: virtual"), "{yaml}");
        assert!(
            !yaml.contains("path"),
            "a virtual domain writes no path: {yaml}"
        );
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        let entry = back.domains.get("notes").unwrap();
        assert!(entry.is_virtual());
        assert_eq!(entry.file_path(), None);
    }

    #[test]
    fn save_bytes_creates_parent_dirs_and_writes_the_exact_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("state.json");
        save_bytes(&path, b"{\"v\":1}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"v\":1}");
        // A second write overwrites in place rather than failing because the
        // destination already exists.
        save_bytes(&path, b"{\"v\":2}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"v\":2}");
    }

    /// The names in `dir`, sorted, so a test sees a temporary file left
    /// behind.
    #[cfg(unix)]
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn a_config_saved_over_a_link_is_written_through_it() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dotfiles = tmp.path().join("dotfiles");
        let config = tmp.path().join("config");
        std::fs::create_dir_all(&dotfiles).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        let target = dotfiles.join("crystalline.yaml");
        std::fs::write(&target, "domains: {}\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        // A relative link, as a dotfiles manager makes it.
        let link = config.join("config.yaml");
        std::os::unix::fs::symlink("../dotfiles/crystalline.yaml", &link).unwrap();

        let cfg = GlobalConfig {
            domains_root: Some(PathBuf::from("~/kb")),
            ..GlobalConfig::default()
        };
        save_yaml(&link, &cfg).unwrap();

        let meta = std::fs::symlink_metadata(&link).unwrap();
        assert!(meta.file_type().is_symlink(), "the link stays a link");
        let back: GlobalConfig = load_yaml(&target).unwrap();
        assert_eq!(back.domains_root.as_deref(), Some(Path::new("~/kb")));
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the target keeps its mode");
        assert_eq!(names_in(&config), vec!["config.yaml"]);
        assert_eq!(names_in(&dotfiles), vec!["crystalline.yaml"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_chain_of_links_and_a_dangling_link_are_written_through() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real").join("config.yaml");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "domains: {}\n").unwrap();
        let middle = tmp.path().join("middle.yaml");
        std::os::unix::fs::symlink(&real, &middle).unwrap();
        let first = tmp.path().join("first.yaml");
        std::os::unix::fs::symlink("middle.yaml", &first).unwrap();
        save_bytes_through_link(&first, b"a: 1\n").unwrap();
        assert!(
            std::fs::symlink_metadata(&first)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            std::fs::symlink_metadata(&middle)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&real).unwrap(), b"a: 1\n");

        // A link whose target is not there yet: the target is created.
        let dangling = tmp.path().join("dangling.yaml");
        let missing = tmp.path().join("later").join("config.yaml");
        std::os::unix::fs::symlink(&missing, &dangling).unwrap();
        save_bytes_through_link(&dangling, b"b: 2\n").unwrap();
        assert!(
            std::fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&missing).unwrap(), b"b: 2\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_plain_config_keeps_its_mode_when_saved() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.yaml");
        std::fs::write(&path, "domains: {}\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        save_yaml(&path, &GlobalConfig::default()).unwrap();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(names_in(tmp.path()), vec!["config.yaml"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_appdata_is_refused_inside_a_package() {
        let home = tempfile::tempdir().unwrap();
        let fence = appdata_fence(home.path());
        let inside = home.path().join("roaming").join("x").join("config.yaml");
        let link = home.path().join("config.yaml");
        std::os::unix::fs::symlink(&inside, &link).unwrap();
        let err = save_bytes_through_link_in(&link, b"a: 1\n", Some(&fence)).unwrap_err();
        assert!(matches!(err, ConfigError::PackagedWrite { .. }), "{err}");
        assert!(!home.path().join("roaming").exists());
    }

    fn appdata_fence(home: &Path) -> WriteFence {
        WriteFence::new(
            "this command runs inside an app package",
            vec![home.join("roaming"), home.join("local")],
            vec![home.join("roaming").join("crystalline").join("hooks")],
        )
    }

    #[test]
    fn a_fenced_save_under_appdata_fails_and_creates_nothing() {
        let home = tempfile::tempdir().unwrap();
        let fence = appdata_fence(home.path());
        for root in ["roaming", "local"] {
            let path = home
                .path()
                .join(root)
                .join("crystalline")
                .join("config.yaml");
            let err = save_bytes_in(&path, b"domains: {}", Some(&fence)).unwrap_err();
            assert!(
                matches!(&err, ConfigError::PackagedWrite { reason, .. } if reason.contains("app package")),
                "{err}"
            );
            assert!(
                !home.path().join(root).exists(),
                "not even the parent folder is created"
            );
        }
    }

    #[test]
    fn a_fenced_save_to_the_hooks_folder_or_outside_appdata_goes_ahead() {
        let home = tempfile::tempdir().unwrap();
        let fence = appdata_fence(home.path());
        let hook = home
            .path()
            .join("roaming")
            .join("crystalline")
            .join("hooks")
            .join("s.json");
        save_bytes_in(&hook, b"{}", Some(&fence)).unwrap();
        assert_eq!(std::fs::read(&hook).unwrap(), b"{}");
        let outside = home.path().join("data").join("index.yaml");
        save_bytes_in(&outside, b"x", Some(&fence)).unwrap();
        assert_eq!(std::fs::read(&outside).unwrap(), b"x");
    }

    #[test]
    fn the_atomic_helpers_refuse_a_fenced_path() {
        let home = tempfile::tempdir().unwrap();
        let fence = appdata_fence(home.path());
        let dir = home.path().join("roaming").join("crystalline");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("sources.json");
        let err = write_atomic_in(&target, b"{}", Some(&fence)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        let src = home.path().join("src.txt");
        std::fs::write(&src, b"x").unwrap();
        let err = copy_atomic_in(&src, &target, Some(&fence)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "no temp file and no target were written"
        );
    }

    #[test]
    fn a_local_appdata_inside_a_package_falls_back_to_the_known_folder() {
        let known = || Some(PathBuf::from(r"C:\Users\a\AppData\Local"));
        let packaged = std::ffi::OsString::from(
            r"C:\Users\a\AppData\Local\Packages\Claude_x\LocalCache\Local",
        );
        assert_eq!(
            local_root(Some(&packaged), known),
            Some(PathBuf::from(r"C:\Users\a\AppData\Local"))
        );
        let real = std::ffi::OsString::from(r"D:\local");
        assert_eq!(
            local_root(Some(&real), known),
            Some(PathBuf::from(r"D:\local"))
        );
        assert_eq!(
            local_root(Some(std::ffi::OsStr::new("")), known),
            Some(PathBuf::from(r"C:\Users\a\AppData\Local"))
        );
        assert!(names_package_store(Path::new(
            r"C:\u\AppData\Local\Packages\Claude_x\LocalCache\Roaming"
        )));
        assert!(!names_package_store(Path::new(r"C:\u\AppData\Local")));
    }

    #[test]
    fn legacy_bare_path_entry_parses_as_a_file_domain() {
        // The historical shape (`name: { path: ... }`) still parses to a file
        // domain with the default kind.
        let yaml = "domains:\n  eng:\n    path: /knowledge/eng\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(yaml).unwrap();
        let entry = cfg.domains.get("eng").unwrap();
        assert!(!entry.is_virtual());
        assert_eq!(entry.file_path(), Some(PathBuf::from("/knowledge/eng")));
    }

    #[test]
    fn constructors_default_provision_to_none() {
        assert_eq!(DomainEntry::file("/knowledge/eng").provision, None);
        assert_eq!(DomainEntry::virtual_domain().provision, None);
    }

    #[test]
    fn pre_existing_shape_round_trips_byte_identically_with_provision_absent() {
        // A config written before `provision` existed - a bare path entry with
        // no kind, no origin, no provision - must serialize back to exactly
        // the same bytes, with no `provision:` key anywhere.
        let yaml = "domains:\n  eng:\n    path: /knowledge/eng\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(yaml).unwrap();
        assert_eq!(cfg.domains.get("eng").unwrap().provision, None);
        let out = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(
            !out.contains("provision"),
            "no provision line for a pre-existing entry: {out}"
        );
        assert_eq!(out, yaml);
    }

    #[test]
    fn review_mode_round_trips_and_is_absent_from_a_direct_domain() {
        // A domain in review mode says so in one line, and a domain that is
        // not in review mode writes nothing at all - the same rule `kind` and
        // `provision` follow, so a configuration written before review mode
        // existed stays byte-identical.
        let mut domains = IndexMap::new();
        let mut reviewed = DomainEntry::file("/knowledge/team");
        reviewed.review = Some(ReviewMode::Overlay);
        domains.insert("team".to_string(), reviewed);
        domains.insert("solo".to_string(), DomainEntry::file("/knowledge/solo"));
        let cfg = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("review: overlay"), "{yaml}");
        assert_eq!(
            yaml.matches("review").count(),
            1,
            "only the reviewed domain says so: {yaml}"
        );
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, cfg);
        assert!(back.domains.get("team").unwrap().is_overlay());
        assert!(!back.domains.get("solo").unwrap().is_overlay());
        assert_eq!(DomainEntry::file("/knowledge/eng").review, None);
        assert_eq!(DomainEntry::virtual_domain().review, None);
    }

    #[test]
    fn provision_true_and_false_round_trip() {
        let mut domains = IndexMap::new();
        let mut allowed = DomainEntry::file("/knowledge/allowed");
        allowed.provision = Some(Provision::all());
        domains.insert("allowed".to_string(), allowed);
        let mut denied = DomainEntry::file("/knowledge/denied");
        denied.provision = Some(Provision::Deny);
        domains.insert("denied".to_string(), denied);
        let cfg = GlobalConfig {
            domains,
            ..GlobalConfig::default()
        };

        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("provision: true"), "{yaml}");
        assert!(yaml.contains("provision: false"), "{yaml}");
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(
            back.domains.get("allowed").unwrap().provision,
            Some(Provision::all())
        );
        assert_eq!(
            back.domains.get("denied").unwrap().provision,
            Some(Provision::Deny)
        );
    }

    /// The `harbor` domain's `provision` value as it reads from `yaml`, the
    /// text after `provision:` (a scalar or an indented block).
    fn harbor_config(provision: &str) -> String {
        format!("domains:\n  harbor:\n    path: /knowledge/harbor\n    provision:{provision}\n")
    }

    /// Load `text` through [`load_yaml`], the way `config.yaml` is read, and
    /// answer the error text.
    fn load_error(text: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        match load_yaml::<GlobalConfig>(&path) {
            Ok(cfg) => panic!("the load should fail, it read {cfg:?}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn bedrock_dimensions_outside_the_allowed_set_are_refused_at_load() {
        let msg = load_error(
            "embeddings:\n  provider: bedrock\n  model: us.cohere.embed-v4:0\n  dimensions: 384\n",
        );
        assert!(msg.contains("embeddings.dimensions"), "{msg}");
        assert!(msg.contains("256, 512, 1024 or 1536"), "{msg}");
    }

    #[test]
    fn a_bedrock_config_without_a_model_is_refused_at_load() {
        let msg = load_error("embeddings:\n  provider: bedrock\n  model: ''\n");
        assert!(msg.contains("embeddings.model"), "{msg}");
        assert!(msg.contains("us.cohere.embed-v4:0"), "{msg}");
    }

    #[test]
    fn a_valid_bedrock_config_loads_and_round_trips() {
        let text = "embeddings:\n  provider: bedrock\n  model: us.cohere.embed-v4:0\n  region: us-west-2\n  dimensions: 512\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(text).unwrap();
        let e = cfg.embeddings.as_ref().unwrap();
        assert_eq!(e.region.as_deref(), Some("us-west-2"));
        assert_eq!(e.dimensions, Some(512));
        assert_eq!(
            serde_yaml_ng::to_string(&cfg).unwrap(),
            format!("domains: {{}}\n{text}")
        );
    }

    #[test]
    fn background_requests_per_minute_loads_and_round_trips() {
        let text = "embeddings:\n  provider: bedrock\n  model: us.cohere.embed-v4:0\n  background_requests_per_minute: 120\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(text).unwrap();
        assert_eq!(
            cfg.embeddings
                .as_ref()
                .unwrap()
                .background_requests_per_minute,
            Some(120)
        );
        assert_eq!(
            serde_yaml_ng::to_string(&cfg).unwrap(),
            format!("domains: {{}}\n{text}")
        );
    }

    #[test]
    fn background_requests_per_minute_must_be_a_positive_whole_number() {
        for bad in ["0", "-5", "2.5", "fast", "99999999999"] {
            let msg = load_error(&format!(
                "embeddings:\n  provider: openai-compatible\n  model: m\n  background_requests_per_minute: {bad}\n"
            ));
            assert!(
                msg.contains("embeddings.background_requests_per_minute"),
                "{bad}: {msg}"
            );
            assert!(msg.contains("positive whole number"), "{bad}: {msg}");
        }
    }

    /// The checks run on a block made in code too, the way the environment
    /// overlay makes one, and say the same as a file load.
    #[test]
    fn check_refuses_what_a_file_load_refuses() {
        let block = |provider: &str, model: &str| EmbeddingsConfig {
            provider: provider.to_string(),
            model: model.to_string(),
            endpoint: None,
            api_key_env: None,
            region: None,
            dimensions: None,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        };
        assert!(block("bedrock", "us.cohere.embed-v4:0").check().is_ok());
        let msg = block("bedrock", " ").check().unwrap_err();
        assert!(msg.contains("embeddings.model"), "{msg}");
        let mut wrong = block("bedrock", "us.cohere.embed-v4:0");
        wrong.dimensions = Some(384);
        let msg = wrong.check().unwrap_err();
        assert!(msg.contains("embeddings.dimensions"), "{msg}");
        let mut other = block("openai-compatible", "m");
        other.dimensions = Some(384);
        assert!(other.check().is_ok());
        other.background_requests_per_minute = Some(0);
        let msg = other.check().unwrap_err();
        assert!(
            msg.contains("embeddings.background_requests_per_minute"),
            "{msg}"
        );
    }

    #[test]
    fn dimensions_are_not_checked_for_other_providers() {
        let cfg: GlobalConfig = serde_yaml_ng::from_str(
            "embeddings:\n  provider: openai-compatible\n  model: m\n  dimensions: 384\n",
        )
        .unwrap();
        assert_eq!(cfg.embeddings.unwrap().dimensions, Some(384));
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn provision_true_and_false_stay_byte_identical() {
        for value in [" true", " false"] {
            let text = harbor_config(value);
            let cfg: GlobalConfig = serde_yaml_ng::from_str(&text).unwrap();
            assert_eq!(serde_yaml_ng::to_string(&cfg).unwrap(), text);
        }
    }

    #[test]
    fn provision_except_and_also_round_trip_in_yaml_and_json() {
        let text = harbor_config(
            "\n      except:\n      - skills/storm-warnings\n      also:\n      - mcps/lighthouse",
        );
        let cfg: GlobalConfig = serde_yaml_ng::from_str(&text).unwrap();
        let pick = Provision::All {
            except: names(&["skills/storm-warnings"]),
            also: names(&["mcps/lighthouse"]),
        };
        assert_eq!(cfg.domains["harbor"].provision, Some(pick.clone()));
        assert_eq!(serde_yaml_ng::to_string(&cfg).unwrap(), text);

        let json = serde_json::to_value(&cfg).unwrap();
        assert_eq!(
            json["domains"]["harbor"]["provision"],
            serde_json::json!({"except": ["skills/storm-warnings"], "also": ["mcps/lighthouse"]})
        );
        let back: GlobalConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back, cfg);

        // One list alone writes only that list.
        for (pick, key) in [
            (
                Provision::All {
                    except: names(&["agents/bosun"]),
                    also: Vec::new(),
                },
                "except",
            ),
            (
                Provision::All {
                    except: Vec::new(),
                    also: names(&["agents/bosun"]),
                },
                "also",
            ),
        ] {
            let yaml = serde_yaml_ng::to_string(&pick).unwrap();
            assert_eq!(yaml, format!("{key}:\n- agents/bosun\n"));
            assert_eq!(serde_yaml_ng::from_str::<Provision>(&yaml).unwrap(), pick);
            let json = serde_json::to_string(&pick).unwrap();
            assert_eq!(json, format!(r#"{{"{key}":["agents/bosun"]}}"#));
            assert_eq!(serde_json::from_str::<Provision>(&json).unwrap(), pick);
        }
    }

    #[test]
    fn provision_only_round_trips_in_yaml_and_json() {
        let text = harbor_config(
            "\n      only:\n      - commands/charts/plot-route\n      - skills/tide-tables",
        );
        let cfg: GlobalConfig = serde_yaml_ng::from_str(&text).unwrap();
        let pick = Provision::Only(names(&["commands/charts/plot-route", "skills/tide-tables"]));
        assert_eq!(cfg.domains["harbor"].provision, Some(pick.clone()));
        assert_eq!(serde_yaml_ng::to_string(&cfg).unwrap(), text);

        let json = serde_json::to_string(&pick).unwrap();
        assert_eq!(
            json,
            r#"{"only":["commands/charts/plot-route","skills/tide-tables"]}"#
        );
        assert_eq!(serde_json::from_str::<Provision>(&json).unwrap(), pick);
        let back: GlobalConfig =
            serde_json::from_value(serde_json::to_value(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn provision_lists_are_sorted_and_deduped_on_write() {
        let pick = Provision::All {
            except: names(&["skills/b", "skills/a", "skills/b"]),
            also: names(&["mcps/z", "mcps/y", "mcps/z"]),
        };
        assert_eq!(
            serde_yaml_ng::to_string(&pick).unwrap(),
            "except:\n- skills/a\n- skills/b\nalso:\n- mcps/y\n- mcps/z\n"
        );
        assert_eq!(
            serde_json::to_string(&Provision::Only(names(&["b", "a", "a"]))).unwrap(),
            r#"{"only":["a","b"]}"#
        );
        // A hand-written unsorted list reads back normalized.
        let read: Provision = serde_yaml_ng::from_str("only: [b, a, b]").unwrap();
        assert_eq!(read, Provision::Only(names(&["a", "b"])));
    }

    #[test]
    fn an_empty_except_list_writes_true_and_an_empty_only_list_writes_false() {
        let all = Provision::All {
            except: Vec::new(),
            also: Vec::new(),
        };
        assert_eq!(serde_yaml_ng::to_string(&all).unwrap(), "true\n");
        assert_eq!(
            serde_yaml_ng::to_string(&Provision::Only(Vec::new())).unwrap(),
            "false\n"
        );
        assert_eq!(serde_json::to_string(&all).unwrap(), "true");
        assert_eq!(
            serde_json::to_string(&Provision::Only(Vec::new())).unwrap(),
            "false"
        );
        // Read from a hand edit, the empty lists normalize the same way.
        let read: Provision = serde_yaml_ng::from_str("except: []").unwrap();
        assert_eq!(read, Provision::all());
        let read: Provision = serde_yaml_ng::from_str("only: []").unwrap();
        assert_eq!(read, Provision::Deny);
        assert_eq!(Provision::Only(Vec::new()).normalized(), Provision::Deny);
    }

    #[test]
    fn a_misspelled_provision_key_fails_the_load() {
        let err = load_error(&harbor_config(
            "\n      exept:\n      - skills/storm-warnings",
        ));
        assert!(err.contains("domains.harbor.provision"), "{err}");
        assert!(err.contains("`exept`"), "{err}");
        assert!(err.contains("it takes `except`, `also` or `only`"), "{err}");
        let json = serde_json::from_str::<Provision>(r#"{"exept":["a"]}"#).unwrap_err();
        assert!(json.to_string().contains("`exept`"), "{json}");
    }

    #[test]
    fn an_empty_provision_map_fails_the_load() {
        let err = load_error(&harbor_config(" {}"));
        assert!(err.contains("domains.harbor.provision"), "{err}");
        assert!(
            err.contains("`provision` needs `except`, `also` or `only`, or `true` or `false`"),
            "{err}"
        );
        let json = serde_json::from_str::<Provision>("{}").unwrap_err();
        assert!(
            json.to_string()
                .contains("`provision` needs `except`, `also` or `only`, or `true` or `false`"),
            "{json}"
        );
    }

    #[test]
    fn only_beside_except_fails_the_load() {
        let never_both = "`provision` takes `only`, or `except` and `also`, never both";
        for map in [
            "\n      only: [skills/a]\n      except: [skills/b]",
            "\n      also: [skills/b]\n      only: [skills/a]",
        ] {
            let err = load_error(&harbor_config(map));
            assert!(err.contains("domains.harbor.provision"), "{err}");
            assert!(err.contains(never_both), "{err}");
        }
        let json =
            serde_json::from_str::<Provision>(r#"{"only":["a"],"except":["b"]}"#).unwrap_err();
        assert!(json.to_string().contains(never_both), "{json}");
    }

    #[test]
    fn a_malformed_name_loads_and_is_kept() {
        let text = harbor_config("\n      only:\n      - skills");
        let cfg: GlobalConfig = serde_yaml_ng::from_str(&text).unwrap();
        assert_eq!(
            cfg.domains["harbor"].provision,
            Some(Provision::Only(names(&["skills"])))
        );
        assert_eq!(serde_yaml_ng::to_string(&cfg).unwrap(), text);
        let names: Vec<_> = cfg.domains["harbor"]
            .provision
            .as_ref()
            .unwrap()
            .names()
            .collect();
        assert_eq!(names, ["skills"]);
    }

    #[test]
    fn selects_follows_every_form() {
        let except = Provision::All {
            except: names(&["skills/out", "mcps/both"]),
            also: Vec::new(),
        };
        let also = Provision::All {
            except: Vec::new(),
            also: names(&["mcps/taken"]),
        };
        // A hand edit that names one key in both lists: except wins.
        let both = Provision::All {
            except: names(&["mcps/both"]),
            also: names(&["mcps/both", "mcps/taken"]),
        };
        let only = Provision::Only(names(&["skills/in", "mcps/taken"]));
        // (decision, key, optional, selected)
        let table: &[(&Provision, &str, bool, bool)] = &[
            (&Provision::Deny, "skills/in", false, false),
            (&Provision::Deny, "mcps/taken", true, false),
            (&Provision::all(), "skills/in", false, true),
            (&Provision::all(), "mcps/taken", true, false),
            (&except, "skills/out", false, false),
            (&except, "skills/in", false, true),
            (&except, "mcps/taken", true, false),
            (&also, "mcps/taken", true, true),
            (&also, "mcps/other", true, false),
            (&also, "skills/in", false, true),
            (&both, "mcps/both", true, false),
            (&both, "mcps/taken", true, true),
            (&only, "skills/in", false, true),
            (&only, "mcps/taken", true, true),
            (&only, "skills/out", false, false),
            (&only, "mcps/other", true, false),
            // Keys compare exactly.
            (&only, "skills/In", false, false),
        ];
        for (decision, key, optional, selected) in table {
            assert_eq!(
                decision.selects(key, *optional),
                *selected,
                "{decision:?} selects {key} (optional {optional})"
            );
        }
        assert!(!Provision::Deny.includes_any());
        assert!(Provision::all().includes_any());
        assert!(except.includes_any());
        assert!(only.includes_any());
        assert_eq!(
            both.names().collect::<Vec<_>>(),
            ["mcps/both", "mcps/both", "mcps/taken"]
        );
        assert_eq!(Provision::from(true), Provision::all());
        assert_eq!(Provision::from(false), Provision::Deny);
    }

    #[test]
    fn only_true_and_false_are_plain_bools() {
        assert!(Provision::Deny.is_plain_bool());
        assert!(Provision::all().is_plain_bool());
        assert!(
            !Provision::All {
                except: names(&["skills/out"]),
                also: Vec::new(),
            }
            .is_plain_bool()
        );
        assert!(
            !Provision::All {
                except: Vec::new(),
                also: names(&["mcps/taken"]),
            }
            .is_plain_bool()
        );
        assert!(!Provision::Only(names(&["skills/in"])).is_plain_bool());
    }

    #[test]
    fn fingerprint_is_none_for_plain_true() {
        assert_eq!(Provision::all().fingerprint(), None);
        assert_eq!(
            Provision::All {
                except: Vec::new(),
                also: Vec::new()
            }
            .fingerprint(),
            None
        );
        assert_eq!(Provision::Deny.fingerprint().as_deref(), Some("deny"));
        assert_eq!(
            Provision::All {
                except: names(&["b", "a"]),
                also: names(&["c"]),
            }
            .fingerprint()
            .as_deref(),
            Some("except=a,b;also=c")
        );
        assert_eq!(
            Provision::All {
                except: Vec::new(),
                also: names(&["c"]),
            }
            .fingerprint()
            .as_deref(),
            Some("also=c")
        );
        assert_eq!(
            Provision::Only(names(&["b", "a", "b"]))
                .fingerprint()
                .as_deref(),
            Some("only=a,b")
        );
    }

    /// The two login throttle keys default, read back and round trip through
    /// the file, and `0` is how the ceiling spells "off".
    #[test]
    fn the_login_throttle_keys_default_and_read_back() {
        let mut config = GlobalConfig::default();
        assert_eq!(
            config.auth_login_free_attempts(),
            DEFAULT_LOGIN_FREE_ATTEMPTS
        );
        assert_eq!(
            config.auth_login_max_delay(),
            std::time::Duration::from_secs(DEFAULT_LOGIN_MAX_DELAY_SECS)
        );

        config.auth = Some(AuthConfig {
            login: Some(LoginConfig {
                free_attempts: Some(1),
                max_delay: Some(0),
            }),
            ..AuthConfig::default()
        });
        assert_eq!(config.auth_login_free_attempts(), 1);
        assert!(
            config.auth_login_max_delay().is_zero(),
            "zero is how the key spells off"
        );

        let yaml = serde_yaml_ng::to_string(&config).unwrap();
        assert!(yaml.contains("free_attempts: 1"), "{yaml}");
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, config);
    }

    #[test]
    fn an_entry_without_the_new_fields_round_trips_byte_for_byte() {
        let yaml = "domains:\n  eng:\n    path: /tmp/eng\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(yaml).unwrap();
        let entry = &cfg.domains["eng"];
        assert_eq!(entry.name_origin, None);
        assert!(entry.aliases.is_empty());
        assert_eq!(entry.canonical_seen, None);
        let back = serde_yaml_ng::to_string(&cfg).unwrap();
        assert_eq!(back, yaml);
    }

    #[test]
    fn name_origin_and_aliases_are_written_only_when_set() {
        let mut entry = DomainEntry::file("/tmp/eng").with_name_origin(NameOrigin::Derived);
        entry.aliases.push("eng-knowledge".to_string());
        let mut cfg = GlobalConfig::default();
        cfg.domains.insert("eng".to_string(), entry);
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("name_origin: derived"), "{yaml}");
        assert!(yaml.contains("- eng-knowledge"), "{yaml}");
        assert!(!yaml.contains("canonical_seen"), "{yaml}");
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn a_canonical_seen_value_round_trips() {
        let mut entry = DomainEntry::file("/tmp/eng");
        entry.canonical_seen = Some("platform".to_string());
        let mut cfg = GlobalConfig::default();
        cfg.domains.insert("eng".to_string(), entry);
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("canonical_seen: platform"), "{yaml}");
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(
            back.domains["eng"].canonical_seen.as_deref(),
            Some("platform")
        );
        assert_eq!(back, cfg);
    }

    #[test]
    fn a_rename_question_round_trips_and_is_left_out_when_absent() {
        let mut entry = DomainEntry::file("/tmp/eng");
        let plain = serde_yaml_ng::to_string(&entry).unwrap();
        assert!(!plain.contains("rename_question"), "{plain}");
        entry.rename_question = Some(RenameQuestion {
            from: "eng".to_string(),
            to: "platform".to_string(),
            seen_at: "2026-10-21T08:00:00+00:00".to_string(),
            answered: Some(RenameAnswer::Keep),
        });
        let mut cfg = GlobalConfig::default();
        cfg.domains.insert("eng".to_string(), entry);
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("answered: keep"), "{yaml}");
        let back: GlobalConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, cfg);

        let open = "from: eng\nto: platform\nseen_at: 2026-10-21T08:00:00+00:00\n";
        let question: RenameQuestion = serde_yaml_ng::from_str(open).unwrap();
        assert_eq!(question.answered, None);
    }

    #[test]
    fn a_plain_appdata_is_taken_as_it_is() {
        let known = || -> Option<PathBuf> { panic!("the known folder is not asked") };
        assert_eq!(
            roaming_root(
                Some(std::ffi::OsStr::new(r"C:\Users\ada\AppData\Roaming")),
                known
            ),
            Some(PathBuf::from(r"C:\Users\ada\AppData\Roaming"))
        );
        assert_eq!(
            roaming_root(Some(std::ffi::OsStr::new("/tmp/cq-x/roaming")), || None),
            Some(PathBuf::from("/tmp/cq-x/roaming")),
            "a test home's APPDATA is kept"
        );
    }

    #[test]
    fn an_appdata_inside_a_package_local_cache_resolves_from_the_known_folder() {
        let real = PathBuf::from(r"C:\Users\ada\AppData\Roaming");
        for private in [
            r"C:\Users\ada\AppData\Local\Packages\Claude_pzs8sxrjxfjjc\LocalCache\Roaming",
            r"c:\users\ada\appdata\local\packages\claude_pzs8sxrjxfjjc\localcache\roaming\",
            "/c/Users/ada/AppData/Local/Packages/X/LocalCache/Roaming",
        ] {
            assert_eq!(
                roaming_root(Some(std::ffi::OsStr::new(private)), || Some(real.clone())),
                Some(real.clone()),
                "{private}"
            );
        }
    }

    #[test]
    fn no_appdata_asks_the_known_folder_and_nothing_at_all_is_none() {
        let real = PathBuf::from(r"C:\Users\ada\AppData\Roaming");
        assert_eq!(
            roaming_root(None, || Some(real.clone())),
            Some(real.clone())
        );
        assert_eq!(
            roaming_root(Some(std::ffi::OsStr::new("")), || Some(real.clone())),
            Some(real)
        );
        assert_eq!(roaming_root(None, || None), None);
    }

    #[test]
    fn only_the_whole_packages_localcache_roaming_shape_is_a_private_store() {
        assert!(names_package_local_cache(std::path::Path::new(
            r"D:\u\AppData\Local\Packages\Claude_x\LocalCache\Roaming"
        )));
        assert!(!names_package_local_cache(std::path::Path::new(
            r"D:\u\AppData\Local\Packages\Claude_x\LocalState"
        )));
        assert!(
            !names_package_local_cache(std::path::Path::new(r"D:\Packages\LocalCache\Roaming")),
            "the package folder name is required"
        );
        assert!(!names_package_local_cache(std::path::Path::new(
            r"D:\u\AppData\Roaming"
        )));
    }

    /// The `embeddings` block as 0.42.1 reads it: both fields are required.
    #[derive(Deserialize)]
    struct OlderConfig {
        embeddings: OlderEmbeddings,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct OlderEmbeddings {
        provider: String,
        model: String,
    }

    fn older(provider: &str, model: &str) -> OlderEmbeddings {
        OlderEmbeddings {
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }

    /// The `embeddings.acceleration` a configuration writes.
    fn written_acceleration(cfg: &GlobalConfig) -> serde_json::Value {
        serde_json::to_value(cfg).unwrap()["embeddings"]["acceleration"].clone()
    }

    #[test]
    fn an_embeddings_block_with_only_acceleration_parses() {
        // Unquoted, as a person writes it, and an empty block.
        for (yaml, off) in [
            ("embeddings:\n  acceleration: off\n", true),
            ("embeddings: {}\n", false),
        ] {
            let cfg: GlobalConfig = serde_yaml_ng::from_str(yaml).unwrap();
            assert_eq!(cfg.acceleration_off(), off, "{yaml}");
            let block = cfg.embeddings.as_ref().unwrap();
            assert_eq!(block.provider, "local");
            assert_eq!(block.model, "");
            // What is written reads back the same, and an older version
            // reads it too.
            let written = serde_yaml_ng::to_string(&cfg).unwrap();
            let read: GlobalConfig = serde_yaml_ng::from_str(&written).unwrap();
            assert_eq!(read, cfg);
            let before: OlderConfig =
                serde_yaml_ng::from_str(&written).unwrap_or_else(|e| panic!("{e}: {written}"));
            assert_eq!(before.embeddings, older("local", ""), "{written}");
        }
        assert!(!GlobalConfig::default().acceleration_off());
    }

    #[test]
    fn a_block_with_an_empty_model_keeps_both_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, "embeddings:\n  provider: local\n  model: ''\n").unwrap();
        let cfg: GlobalConfig = load_yaml(&path).unwrap();
        save_yaml(&path, &cfg).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let before: OlderConfig =
            serde_yaml_ng::from_str(&written).unwrap_or_else(|e| panic!("{e}: {written}"));
        assert_eq!(before.embeddings, older("local", ""), "{written}");
    }

    #[test]
    fn a_config_without_the_key_writes_none_back() {
        let block = "embeddings:\n  provider: local\n  model: bge-small-en-v1.5\n";
        let cfg: GlobalConfig = serde_yaml_ng::from_str(block).unwrap();
        let written = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!written.contains("acceleration"), "{written}");
        // A written `auto` is somebody's choice and stays.
        let cfg: GlobalConfig =
            serde_yaml_ng::from_str(&format!("{block}  acceleration: auto\n")).unwrap();
        assert_eq!(written_acceleration(&cfg), "auto");
    }

    #[test]
    fn a_wrong_acceleration_value_names_the_key() {
        for value in ["fast", "3", "true", "[]"] {
            let msg = serde_yaml_ng::from_str::<GlobalConfig>(&format!(
                "embeddings:\n  acceleration: {value}\n"
            ))
            .unwrap_err()
            .to_string();
            assert!(
                msg.contains("embeddings.acceleration must be auto or off"),
                "{value}: {msg}"
            );
        }
    }
}
